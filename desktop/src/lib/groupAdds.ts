import type { Friend, RemotePrincipalSummary } from "./api";

/** Someone to add to a group: their address as the runtime takes it. */
export interface GroupAdd {
  id: string;
  label: string;
}

/** Your friends, the only people you can add (runtime ADR-169 D1). */
export function friendRows(friends: Friend[] | undefined): GroupAdd[] {
  return (friends ?? []).map((f) => ({
    id: `user:hub:${f.account}`,
    label: f.name ?? (f.handle ? `@${f.handle}` : f.account),
  }));
}

/** Pekos on other computers, by PekoHub ID: the runtime takes no other name for them. */
export function remotePekos(remotes: RemotePrincipalSummary[] | undefined): GroupAdd[] {
  return (remotes ?? []).flatMap((r) =>
    r.hubId ? [{ id: `peko:hub:${r.hubId}`, label: `${r.displayName || r.principalName} (@${r.owner}/${r.principalName})` }] : [],
  );
}
