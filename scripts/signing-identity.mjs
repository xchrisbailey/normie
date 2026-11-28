// The certificate Normie signs itself with on this Mac. macOS ties a Keychain "Always Allow" to the app's signature;
// an ad-hoc signature changes with every build, so each new build asks for "normie Safe Storage" again. Signed with
// the same certificate every time, the signature (and the Always Allow) carries over from build to build.
// `npm run signing-cert` makes it once; `npm run package` uses it when it's there.
import { spawnSync } from 'node:child_process';

export const IDENTITY = 'Normie Local Signing';

/** Whether the login keychain has the certificate and its key, trusted for code signing. */
export function hasIdentity() {
  if (process.platform !== 'darwin') {
    return false;
  }
  const found = spawnSync('/usr/bin/security', ['find-identity', '-v', '-p', 'codesigning'], { encoding: 'utf8' });
  return found.status === 0 && found.stdout.includes(`"${IDENTITY}"`);
}
