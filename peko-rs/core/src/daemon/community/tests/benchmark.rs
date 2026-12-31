//! Opt-in half of the Hub's community pilot test. The other half runs a
//! disposable HTTP Hub and supplies its synthetic computer identity.
use super::*;
use crate::tunnel::{hub_call, registration, PekoHubCredential};
use peko_providers::{InMemorySecretStore, LlmResolver, ModelCatalog};
use std::io::Write;

#[path = "../../../../tests/common/real_llm.rs"]
mod real_llm;

#[derive(Deserialize)]
struct Pilot {
    origin: String,
    account: String,
    did: String,
    key: [u8; 32],
    spaces: [Uuid; 2],
    peko: Uuid,
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "started by the isolated PekoHub community benchmark"]
#[serial_test::serial]
async fn hosted_pilot() -> Result<()> {
    let setup: Pilot = serde_json::from_str(&std::env::var("PEKO_COMMUNITY_PILOT")?)?;
    ensure!(setup
        .origin
        .strip_prefix("http://127.0.0.1:")
        .is_some_and(|port| port.parse::<u16>().is_ok()));
    let tmp = tempfile::tempdir()?;
    let _restore = PekoHome(std::env::var_os("PEKO_HOME"));
    std::env::set_var("PEKO_HOME", tmp.path());
    peko_identity::init_test_env();
    let catalog = tmp.path().join("models.toml");
    let (resolver, mock, model) = if let Some(home) = std::env::var_os("PEKO_PILOT_HOME") {
        // A model signed in to in a test home. Only its model list and vault
        // are read; its pekos stay asleep. Its engine must not be running.
        let home = std::path::PathBuf::from(home);
        std::fs::copy(home.join("models.toml"), &catalog)?;
        let vault = Arc::new(crate::common::vault::Vault::load(home.join("vault.enc"))?);
        let secrets = crate::common::vault_secret_store::VaultSecretStore::new(Arc::clone(&vault));
        let provider =
            crate::common::vault_credential_provider::VaultCredentialProvider::new(vault);
        (
            Arc::new(
                LlmResolver::new(
                    ModelCatalog::load_or_init(&catalog).await?,
                    Arc::new(secrets),
                )
                .with_credential_provider(Arc::new(provider)),
            ),
            None,
            "luna",
        )
    } else if std::env::var("PEKO_PILOT_TRACK").as_deref() == Ok("live") {
        let real = real_llm::RealLlm::from_env()
            .ok_or_else(|| anyhow::anyhow!(real_llm::RealLlm::missing_env()))?;
        let catalog = ModelCatalog::load_or_init(&catalog).await?;
        let mut entry = real.catalog_entry();
        entry.max_output_tokens = Some(256);
        catalog.upsert(entry).await?;
        (
            Arc::new(
                LlmResolver::new(catalog, Arc::new(InMemorySecretStore::default()))
                    .with_env_bootstrap(),
            ),
            None,
            real_llm::REAL_LLM_MODEL_ID,
        )
    } else {
        let (llm, adapter) = LlmResolver::mock(peko_providers::MockAdapter::new(), catalog).await;
        (llm, Some(adapter), "mock")
    };
    let (manager, peko, port, paths) = fixture(tmp.path(), resolver, model).await;
    let actors = registration::actor_store(&paths);
    actors.ensure_local_user(&setup.did).await?;
    actors.link_local_user(&setup.did, &setup.account).await?;
    PekoHubCredential {
        url: format!("{}/v1/tunnel", setup.origin.replacen("http:", "ws:", 1)),
        runtime_id: String::new(),
        tls: None,
    }
    .save_to_file(&paths.pekohub_config())?;
    hub_call::install(Arc::new(hub_call::HubCaller::new(
        paths,
        setup.did,
        Arc::new(ed25519_dalek::SigningKey::from_bytes(&setup.key)),
    )));
    port.register_actor(
        &ActorRef::from(&peko.id),
        Some(&setup.peko.to_string()),
        None,
        None,
        Some("ada"),
        peko_channel::Registration::Public,
    )
    .await?;
    let runs = StreamingRuns::default();
    let roots = setup.spaces.map(|community_id| CommunityBinding {
        hub: setup.origin.clone(),
        community_id,
        peko_id: setup.peko,
        channel_id: None,
    });
    let decide = |enabled| {
        Some(HostingChange {
            peko_id: setup.peko,
            enabled,
            invite: None,
            note: None,
        })
    };
    for root in &roots {
        let (_, rows) = hosting(&manager, &root.hub, root.community_id, None).await?;
        // The pilot's Hub brought it in; this computer has not chosen yet.
        ensure!(rows.len() == 1 && rows[0].member && !rows[0].enabled);
        hosting(&manager, &root.hub, root.community_id, decide(true)).await?;
        poll(&manager, &runs, &peko, root, None).await?;
    }
    let turns = manager
        .peer_child_turns_for(&peko)
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let counts = || async {
        let rows = turns
            .session_manager()
            .write()
            .await
            .list_all_sessions(false)
            .await
            .unwrap();
        rows.iter().filter(|row| row.community.is_some()).count()
    };
    ensure!(counts().await == 2);
    println!("PILOT ready");
    std::io::stdout().flush()?;
    for line in std::io::stdin().lines().take(128) {
        let line = line?;
        if line == "stop" {
            break;
        }
        let (index, answer) = line.split_once(' ').unwrap_or((&line, ""));
        let root = &roots[index.parse::<usize>()?];
        // What the peko is told of itself, and its owner's note.
        if let Some(text) = answer.strip_prefix("!describe ") {
            peko.config.write().await.identity.description = Some(text.into());
            println!("PILOT ok");
            std::io::stdout().flush()?;
            continue;
        }
        if let Some(text) = answer.strip_prefix("!note ") {
            let mut change = decide(true);
            if let Some(change) = &mut change {
                change.note = Some(text.into());
            }
            hosting(&manager, &root.hub, root.community_id, change).await?;
            println!("PILOT ok");
            std::io::stdout().flush()?;
            continue;
        }
        if let Some(adapter) = mock.as_ref().filter(|_| !answer.is_empty()) {
            match answer {
                // The words of the last model request, for the Hub's half.
                "!seen" => {
                    let requests = adapter.recorded_requests();
                    let last = requests.last().map(|r| serde_json::to_string(&r.messages));
                    println!("PILOT {}", last.transpose()?.unwrap_or_default());
                    std::io::stdout().flush()?;
                    continue;
                }
                "!clear" => {
                    adapter.clear();
                    println!("PILOT ok");
                    std::io::stdout().flush()?;
                    continue;
                }
                "!fail" => (0..8).for_each(|_| adapter.queue_error("The model is down")),
                // The answer hangs until PekoHub or a person stops the turn.
                "!hold" => {
                    adapter.queue_text("Too late.");
                    let _held = adapter.hold_last();
                    let before = adapter.recorded_requests().len();
                    let started = async {
                        while adapter.recorded_requests().len() == before {
                            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                        }
                        println!("PILOT holding");
                        std::io::stdout().flush()
                    };
                    let turn = poll(&manager, &runs, &peko, root, None);
                    let (turn, told) = tokio::join!(turn, started);
                    told?;
                    adapter.clear();
                    println!(
                        "PILOT {}",
                        if turn.is_err() { "stopped" } else { "finished" }
                    );
                    std::io::stdout().flush()?;
                    continue;
                }
                "!long" => adapter.queue_text("One sentence here. ".repeat(400)),
                text => adapter.queue_text(text),
            }
        }
        let start = std::time::Instant::now();
        // The poller logs a refused turn and goes on.
        if let Err(error) = poll(&manager, &runs, &peko, root, None).await {
            eprintln!("poll: {error:#}");
        }
        if let Some(adapter) = mock.as_ref().filter(|_| answer == "!fail") {
            adapter.clear();
        }
        println!("PILOT {} {}", start.elapsed().as_millis(), counts().await);
        std::io::stdout().flush()?;
    }
    for root in &roots {
        hosting(&manager, &root.hub, root.community_id, decide(false)).await?;
        ensure!(poll(&manager, &runs, &peko, root, None).await.is_err());
    }
    ensure!(permissions(&peko).await?.is_empty());
    Ok(())
}
