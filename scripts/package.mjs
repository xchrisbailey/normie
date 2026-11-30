// Build and package the Mac app, signed with this Mac's Developer ID Application certificate, or the Normie Local
// Signing one, or ad-hoc (see signing-identity.mjs).
//   npm run package       → the app, a DMG and a zip in dist/
//   npm run package:dir   → just the app
import { execFileSync } from 'node:child_process';
import { IDENTITY, signingIdentity } from './signing-identity.mjs';

const run = (cmd, args) => execFileSync(cmd, args, { stdio: 'inherit' });
const targets = process.argv.slice(2);

run('npm', ['run', 'build']);
const identity = signingIdentity();
if (identity?.teamId) {
  console.log('\nSigning with this Mac\'s Developer ID Application certificate: "Always Allow" carries over between builds.\n');
} else {
  console.warn(
    `\n${identity ? `Signing with "${IDENTITY}"` : 'No signing certificate, so this build is signed ad-hoc'}: macOS will ask for` +
      ` "normie Safe Storage" once after this update. A Developer ID Application certificate in the keychain stops that.\n`,
  );
}
// electron-builder wants a Developer ID named without its prefix, and picks the certificate by type itself.
// No timestamp: it needs Apple's server, and only notarization uses it.
const name = identity?.name.replace(/^Developer ID Application: /, '');
const signing = name ? [`-c.mac.identity=${name}`, '-c.mac.timestamp=none'] : [];
run('npx', ['electron-builder', '--mac', ...targets, ...signing]);
