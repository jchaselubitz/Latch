/** Private wire contract between the relay and the control plane. */

/** Served by the relay; called by the control plane's revocation worker. */
export const RELAY_INVALIDATE_PATH = '/private/v1/invalidate';
/** Served by the control plane; called by the relay to spend an admission ticket. */
export const RELAY_REDEMPTIONS_PATH = '/private/v1/relay/redemptions';

export interface RelayInvalidationRequest {
  readonly roomId: string;
  /** Unix seconds after which no lease for the room can still be live. */
  readonly notAfter: number;
}

export interface RelayRedemptionRequest {
  readonly ticketId: string;
  readonly attemptId: string;
}

/** Redemption response. */
export interface RelayLease {
  readonly leaseId: string;
  readonly expiresAt: number;
}
