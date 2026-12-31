import { createPrivateKey, sign, type KeyObject } from 'node:crypto';
import type { AdmissionClaims, LeaseExtensionClaims } from './admission-contract.ts';

export interface AdmissionPayload extends AdmissionClaims, Partial<Pick<LeaseExtensionClaims, 'leaseId'>> {}

/** Produces the compact Ed25519 admission/lease token consumed by the relay. */
export function signAdmission(payload: AdmissionPayload, privateKey: string | KeyObject): string {
  const header = Buffer.from(JSON.stringify({ alg: 'EdDSA', kid: payload.kid })).toString('base64url');
  const body = Buffer.from(JSON.stringify(payload)).toString('base64url');
  const key = typeof privateKey === 'string' ? createPrivateKey(privateKey) : privateKey;
  const signature = sign(null, Buffer.from(`${header}.${body}`), key);
  return `${header}.${body}.${signature.toString('base64url')}`;
}
