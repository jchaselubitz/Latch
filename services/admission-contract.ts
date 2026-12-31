/** Shared wire contract for control-plane admission tokens and relay claims. */
/** Audience every admission token and lease extension is minted for. */
export const ADMISSION_AUDIENCE = 'latch-relay';

/** Lifetime of a single-use admission ticket, in seconds. */
export const ADMISSION_TTL_SECONDS = 60;
/** Lifetime of a lease extension delivered over the relay control channel, in seconds. */
export const LEASE_TTL_SECONDS = 600;
/** Clock skew the relay tolerates on top of a token's nominal lifetime, in seconds. */
export const CLAIM_CLOCK_SKEW_SECONDS = 5;

export const ADMISSION_ROLES = ['host', 'controller'] as const;
export type AdmissionRole = (typeof ADMISSION_ROLES)[number];
export const ADMISSION_PURPOSES = ['enrollment', 'session'] as const;
export type AdmissionPurpose = (typeof ADMISSION_PURPOSES)[number];

/** Opaque relay room id: 32 random bytes, base64url. */
export const ROOM_ID_PATTERN = /^[A-Za-z0-9_-]{43}$/;
/** Ticket, lease and redemption-attempt ids carried by or alongside claims. */
export const CLAIM_ID_PATTERN = /^[A-Za-z0-9_-]{16,96}$/;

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

/** A renewal of an existing lease: admission claims bound to that lease. */
export interface LeaseExtensionClaims extends AdmissionClaims {
  readonly leaseId: string;
}

// Keyed records so the compiler rejects a missing or unknown claim name.
/** Exactly the fields of an admission token. */
export const ADMISSION_CLAIM_KEYS: readonly string[] = Object.keys({
  iss: true, aud: true, kid: true, roomId: true, role: true, purpose: true,
  jti: true, generation: true, nbf: true, exp: true, limits: true,
} satisfies Record<keyof AdmissionClaims, true>);
/** Exactly the fields of a lease extension. */
export const LEASE_EXTENSION_KEYS: readonly string[] = [
  ...ADMISSION_CLAIM_KEYS,
  ...Object.keys({ leaseId: true } satisfies Record<Exclude<keyof LeaseExtensionClaims, keyof AdmissionClaims>, true>),
];

export const REMOTE_LINK_LIMITS = {
  maxStreams: 32,
  streamWindowBytes: 262144,
  totalBufferBytes: 8388608,
  recordBytes: 65535,
} as const;
