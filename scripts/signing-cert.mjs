// Make the Normie Local Signing certificate (see signing-identity.mjs): once per Mac. A self-signed code-signing
// certificate in the login keychain, trusted for code signing only, valid for 10 years. macOS asks for your login
// password once, to trust it. To undo: delete "Normie Local Signing" (certificate and key) in Keychain Access.
//   npm run signing-cert
import { execFileSync } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { homedir, tmpdir } from 'node:os';
import path from 'node:path';
import { IDENTITY, hasIdentity } from './signing-identity.mjs';

if (process.platform !== 'darwin') {
  console.error('This is for the Mac that builds Normie.');
  process.exit(1);
}
if (hasIdentity()) {
  console.log(`"${IDENTITY}" is already set up. \`npm run install-app\` signs with it.`);
  process.exit(0);
}

const run = (cmd, args) => execFileSync(cmd, args, { stdio: 'inherit' });
const keychain = path.join(homedir(), 'Library/Keychains/login.keychain-db');
const dir = mkdtempSync(path.join(tmpdir(), 'normie-signing-'));
try {
  const config = path.join(dir, 'cert.cnf');
  const key = path.join(dir, 'key.pem');
  const cert = path.join(dir, 'cert.pem');
  const p12 = path.join(dir, 'identity.p12');
  // Only for moving the key into the keychain; the files are deleted below.
  const password = 'normie';
  writeFileSync(
    config,
    [
      '[req]',
      'distinguished_name = dn',
      'x509_extensions = ext',
      'prompt = no',
      '[dn]',
      `CN = ${IDENTITY}`,
      '[ext]',
      'basicConstraints = critical, CA:false',
      'keyUsage = critical, digitalSignature',
      'extendedKeyUsage = critical, codeSigning',
      '',
    ].join('\n'),
  );
  // macOS's own openssl (LibreSSL): its .p12 files are ones `security import` reads, unlike OpenSSL 3's defaults.
  const openssl = '/usr/bin/openssl';
  run(openssl, ['req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '3650', '-config', config, '-keyout', key, '-out', cert]);
  run(openssl, ['pkcs12', '-export', '-inkey', key, '-in', cert, '-name', IDENTITY, '-out', p12, '-passout', `pass:${password}`]);
  // -T: codesign may use the key without asking.
  run('/usr/bin/security', ['import', p12, '-k', keychain, '-P', password, '-T', '/usr/bin/codesign']);
  console.log('\nmacOS will ask for your login password to trust the certificate for code signing.');
  run('/usr/bin/security', ['add-trusted-cert', '-r', 'trustRoot', '-p', 'codeSign', '-k', keychain, cert]);
} finally {
  rmSync(dir, { recursive: true, force: true });
}

if (!hasIdentity()) {
  console.error(`\n"${IDENTITY}" was added but macOS doesn't list it for code signing. Check it in Keychain Access.`);
  process.exit(1);
}
console.log(
  `\n"${IDENTITY}" is ready; \`npm run install-app\` signs with it. macOS still asks for the keychain once after each` +
    ' update: only a Developer ID Application certificate (with its Team ID) stops that.',
);
