// Build and package the Mac app, signed with the Normie Local Signing certificate when this Mac has it (see
// signing-identity.mjs), ad-hoc otherwise.
//   npm run package       → the app, a DMG and a zip in dist/
//   npm run package:dir   → just the app
import { execFileSync } from 'node:child_process';
import { IDENTITY, hasIdentity } from './signing-identity.mjs';

const run = (cmd, args) => execFileSync(cmd, args, { stdio: 'inherit' });
const targets = process.argv.slice(2);

run('npm', ['run', 'build']);
const signing = hasIdentity()
  ? // No timestamp: it needs Apple's server, and only notarization uses it.
    [`-c.mac.identity=${IDENTITY}`, '-c.mac.timestamp=none']
  : [];
if (signing.length === 0) {
  console.warn(
    `\nNo "${IDENTITY}" certificate in the keychain, so this build is signed ad-hoc and macOS will ask for` +
      ` "normie Safe Storage" again. Run \`npm run signing-cert\` once to fix that.\n`,
  );
}
run('npx', ['electron-builder', '--mac', ...targets, ...signing]);
