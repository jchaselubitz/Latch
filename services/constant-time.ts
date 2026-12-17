import { timingSafeEqual } from 'node:crypto';

/** Constant-time string equality (length is not hidden, contents are). */
export function constantTimeEqual(left: string, right: string): boolean {
  const a = Buffer.from(left, 'utf8');
  const b = Buffer.from(right, 'utf8');
  return a.length === b.length && timingSafeEqual(a, b);
}
