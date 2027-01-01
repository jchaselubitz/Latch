/** Environment loading shared by the control plane and the relay. */

type Env = Record<string, string | undefined>;

/** Returns the trimmed value of `key`, or throws the caller's error type when it is blank. */
export function required(env: Env, key: string, failure: new (message: string) => Error = Error): string {
  const value = env[key]?.trim();
  if (!value) {
    throw new failure(`${key} is required`);
  }
  return value;
}

/** Restores newlines in a PEM stored as one line; an unset value yields ''. */
export function pem(value: string | undefined): string {
  return value?.replace(/\\n/g, '\n').trim() ?? '';
}
