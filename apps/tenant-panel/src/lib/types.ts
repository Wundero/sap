export type SignupMode = "invite" | "approval" | "open" | "closed";

export interface SignupModeView {
  mode: SignupMode;
  inviteRequired: boolean;
}
