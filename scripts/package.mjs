// Build and package the Mac app.
//   npm run package       → the app, a DMG and a zip in dist/
//   npm run package:dir   → just the app
//
// On this Mac it signs with the Developer ID Application certificate, or the Normie Local Signing one, or ad-hoc
// (see signing-identity.mjs). In CI (`CSC_LINK` set, see .github/workflows/release.yml) electron-builder imports the
// Developer ID certificate itself, timestamps the signature and, with the APPLE_API_* variables set, notarizes the app.
import { execFileSync } from 'node:child_process';
import { IDENTITY, signingIdentity } from './signing-identity.mjs';

const run = (cmd, args) => execFileSync(cmd, args, { stdio: 'inherit' });
const targets = process.argv.slice(2);

function localSigning() {
  const identity = signingIdentity();
  if (identity?.teamId) {
    console.log('\nSigning with this Mac\'s Developer ID Application certificate: "Always Allow" carries over between builds.\n');
  } else {
    console.warn(
      `\n${identity ? `Signing with "${IDENTITY}"` : 'No signing certificate, so this build is signed ad-hoc'}: macOS will ask for` +
        ` "normie Safe Storage" once after this update. A Developer ID Application certificate in the keychain stops that.\n`,
    );
  }
  // Library validation under the hardened runtime only accepts code from the app's own Team ID, and a self-signed or
  // ad-hoc build has none, so those builds go without it.
  if (!identity?.teamId) {
    return [`-c.mac.identity=${identity?.name ?? '-'}`, '-c.mac.hardenedRuntime=false'];
  }
  // electron-builder wants a Developer ID named without its prefix, and picks the certificate by type itself.
  // No timestamp: it needs Apple's server, and only notarization uses it.
  return [`-c.mac.identity=${identity.name.replace(/^Developer ID Application: /, '')}`, '-c.mac.timestamp=none'];
}

run('npm', ['run', 'build']);
const signing = process.env.CSC_LINK ? ['-c.dmg.sign=true'] : localSigning();
run('npx', ['electron-builder', '--mac', ...targets, '--publish', 'never', ...signing]);
