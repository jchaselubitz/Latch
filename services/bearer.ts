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

/**
 * Whether the header is `Bearer <expected>`, compared in constant time.
 *
 * Shared secrets are operator-chosen and may hold any non-space characters
 * (for example base64 `+`, `/` and `=`), so this does not apply the
 * credential-token character set that `bearerToken` enforces.
 */
export function bearerSecretMatches(expected: string, header: string | undefined): boolean {
  const match = header ? /^Bearer\s+(\S+)$/.exec(header.trim()) : null;
  const secret = match?.[1];
  return secret !== undefined && constantTimeEqual(secret, expected);
}
