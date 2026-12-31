import { createPublicKey, verify } from 'node:crypto';
import {
  ADMISSION_AUDIENCE,
  ADMISSION_CLAIM_KEYS,
  ADMISSION_PURPOSES,
  ADMISSION_ROLES,
  ADMISSION_TTL_SECONDS,
  CLAIM_CLOCK_SKEW_SECONDS,
  CLAIM_ID_PATTERN,
  LEASE_EXTENSION_KEYS,
  LEASE_TTL_SECONDS,
  REMOTE_LINK_LIMITS,
  ROOM_ID_PATTERN,
  type AdmissionClaims,
  type LeaseExtensionClaims,
} from '../../admission-contract.ts';

export type { AdmissionRole as RelayRole } from '../../admission-contract.ts';
export type { AdmissionPurpose as RoomPurpose } from '../../admission-contract.ts';
export type AdmissionClaim = AdmissionClaims;

export type LeaseExtensionClaim = LeaseExtensionClaims;

const text = (value: string): Buffer => Buffer.from(value, 'base64url');

function object(value: unknown): Record<string, unknown> {
  if (!value || typeof value !== 'object' || Array.isArray(value)) {
    throw new Error('claim is not an object');
  }
  return value as Record<string, unknown>;
}

const hasExactKeys = (value: Record<string, unknown>, keys: readonly string[]): boolean =>
  Object.keys(value).sort().join(',') === [...keys].sort().join(',');

/** Verifies the compact Ed25519 claim and its privacy-preserving v1 shape. */
function verifiedObject(
  token: string,
  publicKeys: ReadonlyMap<string, string>,
  issuer: string,
): { claim: Record<string, unknown>; kid: string } {
  const parts = token.split('.');
  if (parts.length !== 3 || parts.some((part) => part.length === 0)) {
    throw new Error('malformed admission token');
  }
  const header = object(JSON.parse(text(parts[0]!).toString('utf8')));
  if (header.alg !== 'EdDSA' || typeof header.kid !== 'string') {
    throw new Error('unsupported admission signature');
  }
  const key = publicKeys.get(header.kid);
  if (!key || !verify(null, Buffer.from(`${parts[0]}.${parts[1]}`), createPublicKey(key), text(parts[2]!))) {
    throw new Error('invalid admission signature');
  }
  const claim = object(JSON.parse(text(parts[1]!).toString('utf8')));
  if (claim.iss !== issuer || claim.aud !== ADMISSION_AUDIENCE || claim.kid !== header.kid) {
    throw new Error('invalid admission issuer');
  }
  return { claim, kid: header.kid };
}

function validateCommon(claim: Record<string, unknown>, nowSeconds: number, maximumLifetime: number): void {
  if (
    !ROOM_ID_PATTERN.test(String(claim.roomId)) ||
    !CLAIM_ID_PATTERN.test(String(claim.jti)) ||
    !(ADMISSION_ROLES as readonly string[]).includes(String(claim.role)) ||
    !(ADMISSION_PURPOSES as readonly string[]).includes(String(claim.purpose)) ||
    !Number.isSafeInteger(claim.generation) || Number(claim.generation) < 1 ||
    !Number.isSafeInteger(claim.nbf) || !Number.isSafeInteger(claim.exp) ||
    Number(claim.nbf) > nowSeconds + CLAIM_CLOCK_SKEW_SECONDS || Number(claim.exp) <= nowSeconds ||
    Number(claim.exp) - Number(claim.nbf) > maximumLifetime
  ) throw new Error('invalid admission claim');
  const limits = object(claim.limits);
  if (
    limits.maxStreams !== REMOTE_LINK_LIMITS.maxStreams ||
    limits.streamWindowBytes !== REMOTE_LINK_LIMITS.streamWindowBytes ||
    limits.totalBufferBytes !== REMOTE_LINK_LIMITS.totalBufferBytes ||
    limits.recordBytes !== REMOTE_LINK_LIMITS.recordBytes ||
    Object.keys(limits).sort().join(',') !== 'maxStreams,recordBytes,streamWindowBytes,totalBufferBytes'
  ) throw new Error('unsupported admission limits');
}

export function verifyAdmissionClaim(
  token: string,
  publicKeys: ReadonlyMap<string, string>,
  issuer: string,
  nowSeconds: number,
): AdmissionClaim {
  const { claim } = verifiedObject(token, publicKeys, issuer);
  if (!hasExactKeys(claim, ADMISSION_CLAIM_KEYS)) {
    throw new Error('unexpected admission fields');
  }
  validateCommon(claim, nowSeconds, ADMISSION_TTL_SECONDS + CLAIM_CLOCK_SKEW_SECONDS);
  return claim as unknown as AdmissionClaim;
}

/** Verifies a renewal delivered over the authenticated WSS control channel. */
export function verifyLeaseExtensionClaim(
  token: string,
  publicKeys: ReadonlyMap<string, string>,
  issuer: string,
  nowSeconds: number,
): LeaseExtensionClaim {
  const { claim } = verifiedObject(token, publicKeys, issuer);
  if (!hasExactKeys(claim, LEASE_EXTENSION_KEYS) || !CLAIM_ID_PATTERN.test(String(claim.leaseId))) {
    throw new Error('unexpected lease extension fields');
  }
  validateCommon(claim, nowSeconds, LEASE_TTL_SECONDS + CLAIM_CLOCK_SKEW_SECONDS);
  return claim as unknown as LeaseExtensionClaim;
}
