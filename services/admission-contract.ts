/** Shared wire contract for control-plane admission tokens and relay claims. */
/** Audience every admission token and lease extension is minted for. */
export const ADMISSION_AUDIENCE = 'latch-relay';

/** Lifetime of a single-use admission ticket, in seconds. */
export const ADMISSION_TTL_SECONDS = 60;
/** Lifetime of a lease extension delivered over the relay control channel, in seconds. */
export const LEASE_TTL_SECONDS = 600;
/** Clock skew the relay tolerates on top of a token's nominal lifetime, in seconds. */
export const CLAIM_CLOCK_SKEW_SECONDS = 5;

export type AdmissionRole = 'host' | 'controller';
export type AdmissionPurpose = 'enrollment' | 'session';

export interface AdmissionClaims {
  readonly iss: string;
  readonly aud: typeof ADMISSION_AUDIENCE;
  readonly kid: string;
  readonly roomId: string;
  readonly role: AdmissionRole;
  readonly purpose: AdmissionPurpose;
  readonly jti: string;
  readonly generation: number;
  readonly nbf: number;
  readonly exp: number;
  readonly limits: typeof REMOTE_LINK_LIMITS;
}

export const REMOTE_LINK_LIMITS = {
  maxStreams: 32,
  streamWindowBytes: 262144,
  totalBufferBytes: 8388608,
  recordBytes: 65535,
} as const;
