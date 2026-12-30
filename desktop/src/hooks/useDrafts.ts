import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";

import { channelDrafts, principalDecideApproval, type ChannelDraft } from "../lib/api";

const NONE: ChannelDraft[] = [];

/**
 * What your pekos wrote for you to send in a conversation (runtime
 * ADR-165). There is no event for one, so it is asked every few seconds
 * while the conversation is open. An engine too old to have them has none.
 */
export function useChannelDrafts(channelId: string | undefined): ChannelDraft[] {
  const { data } = useQuery({
    queryKey: ["channel-drafts", channelId],
    queryFn: () => channelDrafts(channelId!),
    enabled: !!channelId,
    refetchInterval: 5_000,
    retry: false,
  });
  return data ?? NONE;
}

/**
 * Send (`approve`) or dismiss a drafted message; with `sentText`, close
 * one you changed and sent yourself. Its cards go everywhere at once.
 */
export function useDecideDraft() {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: (params: Parameters<typeof principalDecideApproval>[0]) => principalDecideApproval(params),
    onSettled: (_data, _err, vars) =>
      Promise.all([
        qc.invalidateQueries({ queryKey: ["approvals", vars.name] }),
        qc.invalidateQueries({ queryKey: ["channel-drafts"] }),
        qc.invalidateQueries({ queryKey: ["channel-events"] }),
      ]),
  });
}
