// SPDX-License-Identifier: Apache-2.0
// The rules for a guest account's password, as avmd checks them
// (avm_guest::check_guest_password): 1 to 127 characters, no control
// characters. The form also asks for it twice.

export const MAX_PASSWORD_CHARS = 127;

/** Why `password` (typed twice) cannot be sent, or null. An empty password
 * is "none" and is the caller's to allow or not. */
export function passwordProblem(password: string, repeat: string): string | null {
  if ([...password].length > MAX_PASSWORD_CHARS) return `At most ${MAX_PASSWORD_CHARS} characters.`;
  // eslint-disable-next-line no-control-regex
  if (/[\u0000-\u001f\u007f-\u009f]/.test(password)) return "No line breaks or control characters.";
  if (password !== repeat) return "The two passwords differ.";
  return null;
}

/** How long avmd may wait for a just-started guest before setting it. */
export const PASSWORD_WAIT_SECS = 900;
