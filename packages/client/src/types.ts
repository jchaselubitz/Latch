import type {
  GatewayEndpoints, GatewayFeatures, SharedDirectoryPage, SharedFilePreview, SharedRoots, TerminalCloseReason
} from './generated.ts';
import type { AttentionSessionSummary } from './generated-attention.ts';
import { TERMINAL_CLOSE_CODES } from './generated.ts';

export type {
  GatewayEndpointName,
  GatewayEndpoints,
  GatewayFeatures,
  TerminalCloseReason
} from './generated.ts';
export { TERMINAL_CLOSE_CODES } from './generated.ts';

/// The reason behind one observed close code, or undefined when the gateway
/// sent a code this contract does not define.
export function terminalCloseReason(code: number): TerminalCloseReason | undefined {
  const match = Object.entries(TERMINAL_CLOSE_CODES).find(([, value]) => value === code);
  return match?.[0] as TerminalCloseReason | undefined;
}

export type RetryPolicy = { initialMs: number; maxMs: number; multiplier: number };

export type LatchClientOptions = {
  url: string;
  token: string;
  fetch?: typeof fetch;
  webSocket?: new (url: string, protocols?: string | string[]) => WebSocket;
  retry?: RetryPolicy;
};

export type SessionSummary = {
  id: string;
  name: string;
  title?: string;
  state: string;
  /** Kernel that owns this session, independent of the caller's selector. */
  kernel: string;
  cwd: string;
  command_label: string;
  created_at: string;
  last_activity_at?: string;
  idle_ms?: number;
  source?: { kind: string; externalRunId?: string | null } | null;
  /** The most urgent open attention incident. Absent when there is none. */
  attention?: AttentionSessionSummary;
};

export type ListReport = { sessions: SessionSummary[] };
export type TerminalSize = { cols: number; rows: number };
export type InspectReport = {
  id: string;
  name: string;
  title?: string;
  state: string;
  cwd: string;
  command_label: string;
  created_at: string;
  initial_size: TerminalSize;
  size?: TerminalSize;
  exit?: { code?: number; signal?: string; exited_at: string };
  attached?: number;
};

/**
 * The answer to a stop, whether it came from `latch stop --json` on the Mac or
 * from `POST /v2/sessions/{id}/stop` through a gateway: the same document, so
 * an integration reads one shape wherever it reached Latch from.
 */
export type StopReport = {
  /** Session that was asked to stop. */
  id: string;
  /** State after the request was delivered: `exited`, or `running` when the process survived SIGKILL. */
  state: string;
  /** False when the pane was still live after the escalation window. */
  stopped: boolean;
};

export type TerminalState = 'connecting' | 'open' | 'reconnecting' | 'closed';
export type TerminalCloseInfo = {
  code: number;
  reason: string;
  /// Why the session's single surface ended, when the close was reasoned.
  /// `stolen` means another terminal took it; reattaching steals it back.
  surface?: TerminalCloseReason;
};
export type TerminalHandle = {
  readonly sessionId: string;
  write(bytes: Uint8Array): void;
  resize(size: TerminalSize): void;
  onData(handler: (bytes: Uint8Array) => void): () => void;
  onState(handler: (state: TerminalState) => void): () => void;
  onClose(handler: (info: TerminalCloseInfo) => void): () => void;
  close(): void;
};

export type GatewayCapabilities = {
  protocolVersion: 2;
  productVersion: string;
  capabilities: {
    create: boolean;
    openViewer: boolean;
    localAttach: boolean;
    cloudAttach: boolean;
    selfUpdate: boolean;
    extensions: string[];
  };
  endpoints: GatewayEndpoints;
  features: GatewayFeatures;
  gatewayInstanceId: string;
  operationRetentionSeconds: number;
};

export type LatchClient = {
  listSessions(): Promise<ListReport>;
  inspectSession(options: { sessionId: string }): Promise<InspectReport>;
  gatewayCapabilities(): Promise<GatewayCapabilities>;
  sharedRoots(): Promise<SharedRoots>;
  sharedDirectory(options: { rootId: string; path?: string; cursor?: string }): Promise<SharedDirectoryPage>;
  sharedFilePreview(options: { rootId: string; path: string }): Promise<SharedFilePreview>;
  /**
   * Ends one session's hosted process, leaving its record and dead pane in
   * place. This is `latch stop` reached through the gateway: the same graceful
   * SIGTERM-then-SIGKILL the CLI runs, with no signal, force flag, or timeout
   * to choose, and the same `StopReport` back. It requires the `control` grant.
   *
   * Discovery is consulted first: a gateway that does not advertise
   * `endpoints.stopSession` is refused with the `stop_unsupported` code rather
   * than asked, so an old gateway's 404 is never mistaken for a session that
   * is gone. Repeating a stop is safe, which is what lets a caller retry a
   * request whose answer it never saw.
   */
  stopSession(options: { sessionId: string }): Promise<StopReport>;
  attachTerminal(options: { sessionId: string; cols?: number; rows?: number }): TerminalHandle;
};
