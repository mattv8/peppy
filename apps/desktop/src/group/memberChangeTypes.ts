import type { GroupView } from "@peppy/desktop-ui/bridge-contracts";
import type { DesktopBridge } from "../bridge/bridge";

/** One member change as the native projection reports it (`GroupView.memberChanges`). */
export type MemberChange = GroupView["memberChanges"][number];
export type MemberChangeAction = MemberChange["action"];
export type MemberChangeState = MemberChange["state"];
export type MemberChangeReason = NonNullable<MemberChange["reason"]>;

/** The bridge's request input without the conversation, which the App supplies. */
export type MemberChangeRequest = Omit<Parameters<DesktopBridge["request_group_member_change"]>[0], "conversationId">;
export type MemberChangeResult = Awaited<ReturnType<DesktopBridge["request_group_member_change"]>>;

/** A change, named by what Dismiss needs: its request and the member it is about. */
export type MemberChangeRef = { requestId: string; action: MemberChangeAction; member: string };
