// Generated from schema/demi-protocol.schema.json by generate.mjs. DO NOT EDIT.
export type SessionTraceRecord = {
  "event": TraceEvent;
  "at": Timestamp;
  "sessionFile"?: string | null;
  "previousSessionFile"?: string | null;
  "reason": string;
};
export type AttachBeginParams = {
  "id": AgentId;
  "force"?: boolean;
};
export type AttachEndParams = {
  "id": AgentId;
  "leaseId": string;
};
export type AttachResult = {
  "leaseId": string;
  "argv": Array<string>;
  "cwd": string;
  "env": Record<string, string>;
  "unsetEnv": Array<string>;
  "zmxSession": string;
};
export type AttachStatus = {
  "leaseId": string;
  "state": LeaseState;
  "zmxSession": string;
  "startedAt": Timestamp;
  "notice"?: string | null;
};
export type TraceEvent = "session_start" | "session_shutdown";
export type Timestamp = number;
export type AgentId = string;
export type LeaseState = "releasing" | "attached" | "resuming" | "completed" | "failed";
