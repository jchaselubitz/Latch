// Generated from the attention schema set, version 1, by
// scripts/generate-attention-types.py; do not edit by hand.
// Canonical schema set SHA-256: 5fb346bb73a0e4c8de223d5b2033abb738aaad158a98c37cd7d33f6e11902c16
// Readers treat an unknown category, kind, summary code or suggested action
// as generic.

export const ATTENTION_SCHEMA_VERSION = 1;
export const ATTENTION_EVENT_SCHEMA = 'latch.attention.event/1';
export const ATTENTION_LIST_SCHEMA = 'latch.attention.list/1';
export const ATTENTION_HISTORY_SCHEMA = 'latch.attention.history/1';
export const ATTENTION_SNAPSHOT_SCHEMA = 'latch.attention.snapshot/1';
export const ATTENTION_PREFERENCES_SCHEMA = 'latch.attention.preferences/1';

/** Attention incident id. */
export type AttentionIncidentId = string;

/** Scoped Latch session id. Never a name or a directory. */
export type AttentionSessionRef = string;

/** Opaque device, destination or local-user reference. Never a display name. */
export type AttentionActorRef = string;

/** RFC 3339 UTC. */
export type AttentionTimestamp = string;

/** Opaque '<storeEpoch>:<seq>' position in the attention journal. Clients return it unchanged. */
export type AttentionCursor = string;

/** Attention category. */
export type AttentionCategory =
  | 'needs_input'
  | 'sign_in_required'
  | 'connection_problem'
  | 'rate_limited'
  | 'agent_stopped'
  | 'possibly_stalled';

/** Attention kind. */
export type AttentionKind =
  | 'workspace_trust'
  | 'permission'
  | 'choice'
  | 'confirmation'
  | 'question'
  | 'plan_approval'
  | 'elicitation'
  | 'sign_in'
  | 'retrying'
  | 'retries_exhausted'
  | 'rate_limit'
  | 'crashed'
  | 'exited_error'
  | 'returned_to_shell'
  | 'no_progress';

/** Attention urgency. */
export type AttentionUrgency =
  | 'action_required'
  | 'waiting'
  | 'advisory';

/** Attention status. */
export type AttentionStatus =
  | 'open'
  | 'resolved';

/** 'unknown' freezes the incident: it is neither confirmed nor resolved. */
export type AttentionObservation =
  | 'live'
  | 'unknown';

/** Attention resolution. */
export type AttentionResolution =
  | 'answered'
  | 'resumed'
  | 'superseded'
  | 'session_exited'
  | 'expired';

/** Attention source. */
export type AttentionSource =
  | 'structured'
  | 'screen'
  | 'lifecycle';

/** Code a client turns into its own fixed sentence. No captured text is ever carried. */
export type AttentionSummaryCode =
  | 'waiting_for_directory_trust'
  | 'waiting_for_permission'
  | 'waiting_for_choice'
  | 'waiting_for_confirmation'
  | 'waiting_for_answer'
  | 'waiting_for_plan_approval'
  | 'waiting_for_information'
  | 'sign_in_required'
  | 'connection_retrying'
  | 'connection_retries_exhausted'
  | 'rate_limit_waiting'
  | 'rate_limit_action_required'
  | 'agent_exited_unexpectedly'
  | 'agent_returned_to_shell'
  | 'possibly_stalled';

/** Attention suggested action. */
export type AttentionSuggestedAction =
  | 'open_terminal'
  | 'open_conversation'
  | 'wait'
  | 'sign_in';

/** Attention actor kind. */
export type AttentionActorKind =
  | 'person'
  | 'agent';

/** Attention note code. */
export type AttentionNoteCode =
  | 'investigating'
  | 'will_handle'
  | 'waiting_on_someone'
  | 'deferred';

/** Attention coverage. */
export type AttentionCoverage =
  | 'full'
  | 'limited'
  | 'unavailable';

/** Who is looking. An acknowledgement never changes status and never approves anything. */
export type AttentionAcknowledgement = {
  actorKind: AttentionActorKind;
  actorRef: AttentionActorRef;
  at: AttentionTimestamp;
  note?: AttentionNoteCode;
};

/** The open incident shown on a remote-access session list row. */
export type AttentionSessionSummary = {
  incidentId: AttentionIncidentId;
  category: AttentionCategory;
  summaryCode: AttentionSummaryCode;
  since: AttentionTimestamp;
};

/** One blocker on one session, with one identity for its whole life. Metadata and codes only: no screen text, paths, commands, URLs or transcript content. */
export type AttentionIncident = {
  incidentId: AttentionIncidentId;
  sessionRef: AttentionSessionRef;
  category: AttentionCategory;
  kind: AttentionKind;
  urgency: AttentionUrgency;
  humanAction: boolean;
  status: AttentionStatus;
  observation: AttentionObservation;
  /** Increases by one on every change to this incident. */
  revision: number;
  openedAt: AttentionTimestamp;
  updatedAt: AttentionTimestamp;
  resolvedAt?: AttentionTimestamp;
  resolution?: AttentionResolution;
  retryAt?: AttentionTimestamp;
  sources: AttentionSource[];
  summaryCode: AttentionSummaryCode;
  suggestedAction: AttentionSuggestedAction;
  acknowledgements: AttentionAcknowledgement[];
  /** Derived from preferences. A muted incident stays open and visible. */
  muted: boolean;
  coverage: AttentionCoverage;
  /** True only for a test incident that no session produced. Absent means real. */
  synthetic?: boolean;
};

/** Attention event type. */
export type AttentionEventType =
  | 'opened'
  | 'updated'
  | 'acknowledged'
  | 'resolved';

/** One lifecycle change of one incident. eventId is the idempotency key. */
export type AttentionEvent = {
  schema: 'latch.attention.event/1';
  eventId: string;
  type: AttentionEventType;
  incidentId: AttentionIncidentId;
  sessionRef: AttentionSessionRef;
  revision: number;
  occurredAt: AttentionTimestamp;
  emittedAt: AttentionTimestamp;
  category: AttentionCategory;
  urgency: AttentionUrgency;
  humanAction: boolean;
  summary: AttentionSummaryCode;
  cursor: AttentionCursor;
  synthetic?: boolean;
};

/** Attention coverage reason. */
export type AttentionCoverageReason =
  | 'capacity'
  | 'no_owner'
  | 'observation_lost'
  | 'unsupported_agent'
  | 'unsupported_version'
  | 'unsupported_language'
  | 'screen_only';

/** Attention session coverage. */
export type AttentionSessionCoverage = {
  sessionRef: AttentionSessionRef;
  coverage: AttentionCoverage;
  reason?: AttentionCoverageReason;
};

/** Attention capacity. */
export type AttentionCapacity = {
  watched: number;
  limit: number;
  /** Sessions left unwatched because the limit was hit. */
  dropped: number;
};

/** Whether the list is current and complete. Absent from producers older than this field; a reader treats absence as unknown. */
export type AttentionHealth = {
  /** False when no watchdog owner is running: the incidents are as last recorded and nothing new is being detected. */
  ownerRunning: boolean;
  /** Incidents not opened in this store epoch because the open-incident limit was reached. */
  refusedOpen: number;
  /** The open-incident limit. */
  openLimit: number;
};

/** Incidents as of one journal position, with what is and is not being watched. */
export type AttentionList = {
  schema: 'latch.attention.list/1';
  protocolVersion: 1;
  incidents: AttentionIncident[];
  asOf: AttentionCursor;
  coverage: AttentionSessionCoverage[];
  capacity: AttentionCapacity;
  health?: AttentionHealth;
};

/** A bounded, paged view of resolved incidents. */
export type AttentionHistory = {
  schema: 'latch.attention.history/1';
  protocolVersion: 1;
  /** Resolved incidents only, newest resolution first. */
  incidents: AttentionIncident[];
  asOf: AttentionCursor;
  /** Opaque token for the next older page. Absent on the last page. */
  nextPage?: string;
};

/** Attention gap reason. */
export type AttentionGapReason =
  | 'cursor_expired'
  | 'epoch_changed';

/** Attention events page. */
export type AttentionEventsPage = {
  schema: 'latch.attention.snapshot/1';
  protocolVersion: 1;
  gap: false;
  events: AttentionEvent[];
  /** Resume after this position. */
  cursor: AttentionCursor;
};

/** Attention gap snapshot. */
export type AttentionGapSnapshot = {
  schema: 'latch.attention.snapshot/1';
  protocolVersion: 1;
  gap: true;
  gapReason: AttentionGapReason;
  /** Every open incident. Replace local state with it, then resume after snapshot.asOf. */
  snapshot: AttentionList;
};

/** Answer to 'events after this cursor': the events, or a snapshot when the cursor can no longer be served. */
export type AttentionEventsResponse = AttentionEventsPage | AttentionGapSnapshot;

/** Attention destination kind. */
export type AttentionDestinationKind =
  | 'local_stream'
  | 'webhook'
  | 'mcp_events'
  | 'apns_device'
  | 'desktop';

/** Attention destination state. */
export type AttentionDestinationState =
  | 'active'
  | 'paused'
  | 'revoked'
  | 'failing';

/** Each list names exactly what is delivered. An empty list delivers nothing. */
export type AttentionDestinationFilters = {
  /** True delivers every session, and 'sessions' is then ignored. */
  allSessions: boolean;
  sessions: AttentionSessionRef[];
  categories: AttentionCategory[];
  urgencies: AttentionUrgency[];
  eventTypes: AttentionEventType[];
};

/** Independent grants. A destination starts with none. */
export type AttentionGrants = {
  observeIncidents: boolean;
  /** Reserved. */
  inspectTerminal: false;
  manageIncidents: boolean;
  /** Reserved. */
  controlSession: false;
};

/** Attention delivery outcome. */
export type AttentionDeliveryOutcome =
  | 'accepted'
  | 'failed';

/** Furthest stage confirmed. Latch itself can only confirm transport_accepted. */
export type AttentionDeliveryStage =
  | 'transport_accepted'
  | 'in_context'
  | 'turn_initiated'
  | 'human_notified';

/** Attention delivery failure. */
export type AttentionDeliveryFailure =
  | 'timeout'
  | 'connection_failed'
  | 'rejected'
  | 'unauthorized'
  | 'rate_limited'
  | 'payload_too_large';

/** Attention last delivery. */
export type AttentionLastDelivery = {
  eventId: string;
  at: AttentionTimestamp;
  outcome: AttentionDeliveryOutcome;
  stage?: AttentionDeliveryStage;
  failure?: AttentionDeliveryFailure;
};

/** One subscriber of the attention journal. Endpoint addresses and secrets are host-private configuration and are never part of this record. */
export type AttentionDestination = {
  destinationId: string;
  kind: AttentionDestinationKind;
  filters: AttentionDestinationFilters;
  grants: AttentionGrants;
  state: AttentionDestinationState;
  lastDelivery?: AttentionLastDelivery;
  failureCount: number;
};

/** Attention stall preference. */
export type AttentionStallPreference = {
  /** Off by default. */
  enabled: boolean;
  /** Default 900. */
  afterSeconds: number;
};

/** Attention watch agent. */
export type AttentionWatchAgent =
  | 'claude'
  | 'codex';

/** Attention explicit watch. */
export type AttentionExplicitWatch = {
  sessionRef: AttentionSessionRef;
  agent: AttentionWatchAgent;
};

/** The owner's choices. Muting stops notifications; it never resolves or hides an incident. */
export type AttentionPreferences = {
  schema: 'latch.attention.preferences/1';
  protocolVersion: 1;
  /** Whether the host sends agent completion alerts to paired phones. Hosts that support this setting report its value. */
  completionAlertsEnabled?: boolean;
  mutedCategories: AttentionCategory[];
  mutedSessions: AttentionSessionRef[];
  stall: AttentionStallPreference;
  explicitWatches: AttentionExplicitWatch[];
};
