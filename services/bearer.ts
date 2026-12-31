/** Shared `Authorization: Bearer` parsing for the control plane and the relay. */
import { constantTimeEqual } from './constant-time.ts';

/** Extracts a bearer token from an `Authorization` header value. */
export function bearerToken(header: string | undefined): string | null {
  if (!header) {
    return null;
  }
  const match = /^Bearer\s+([A-Za-z0-9._-]+)$/.exec(header.trim());
  return match?.[1] ?? null;
}

/** Whether the header carries exactly the expected shared secret, compared in constant time. */
export function bearerSecretMatches(expected: string, header: string | undefined): boolean {
  const token = bearerToken(header);
  return token !== null && constantTimeEqual(token, expected);
}
