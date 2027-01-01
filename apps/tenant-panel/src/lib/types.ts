export type SignupMode = "invite" | "approval" | "open" | "closed";

export interface SignupModeView {
  mode: SignupMode;
  inviteRequired: boolean;
}

export interface ActionResult {
  ok: boolean;
  message?: string;
  secret?: { label: string; value: string } | null;
  fields?: Array<{ label: string; value: string }>;
  lines?: string[];
}
