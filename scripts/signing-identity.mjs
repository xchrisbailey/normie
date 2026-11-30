// The certificate Normie signs itself with on this Mac. Normie keeps secrets under "normie Safe Storage" in the
// Keychain, and macOS checks two things before handing them over without asking: the item's trusted apps, which can
// name a certificate, and its partition list, which names an Apple Team ID or else the exact build (its code hash).
// So only a certificate from Apple with a Team ID, a "Developer ID Application" one, keeps "Always Allow" from build
// to build. The self-signed Normie Local Signing certificate (`npm run signing-cert`) can't carry a Team ID: with it,
// or ad-hoc, each new build asks once.
import { spawnSync } from 'node:child_process';

/** The self-signed fallback that `npm run signing-cert` makes. */
export const IDENTITY = 'Normie Local Signing';

function identities() {
  if (process.platform !== 'darwin') {
    return [];
  }
  const found = spawnSync('/usr/bin/security', ['find-identity', '-v', '-p', 'codesigning'], { encoding: 'utf8' });
  return found.status === 0 ? [...found.stdout.matchAll(/^\s*\d+\) [0-9A-F]{40} "(.+)"$/gm)].map((m) => m[1]) : [];
}

/** Whether the login keychain has the Normie Local Signing certificate and its key, trusted for code signing. */
export function hasIdentity() {
  return identities().includes(IDENTITY);
}

/**
 * What to sign with: this Mac's Developer ID Application certificate when it has one, else Normie Local Signing,
 * else nothing (ad-hoc). Found at build time, so no name or Team ID is written into the repo.
 */
export function signingIdentity() {
  const all = identities();
  const developerId = all.find((name) => name.startsWith('Developer ID Application: '));
  if (developerId) {
    return { name: developerId, teamId: true };
  }
  return all.includes(IDENTITY) ? { name: IDENTITY, teamId: false } : undefined;
}
