import { describe, it, afterEach } from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { chmodSync, existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { arch, platform } from 'node:os';
import { dirname, join } from 'node:path';
import { pathToFileURL, fileURLToPath } from 'node:url';
import { createHash } from 'node:crypto';
import { cleanup, makeTmp, runCli } from './helpers.js';

const ROOT = dirname(dirname(fileURLToPath(import.meta.url)));
const VERSION = JSON.parse(readFileSync(join(ROOT, 'package.json'), 'utf8')).version;
const SLUG = `${platform() === 'darwin' ? 'darwin' : 'linux'}-${arch() === 'arm64' ? 'arm64' : 'x86_64'}`;

let dirs = [];
afterEach(() => { dirs.forEach(cleanup); dirs = []; });

const tmp = () => { const dir = makeTmp(); dirs.push(dir); return dir; };

/** A release on disk, served to curl as file:// so nothing reaches the network. */
function release() {
  const root = tmp();
  const stage = tmp();
  mkdirSync(join(stage, 'tandem'));
  const bin = join(stage, 'tandem', 'tandem');
  writeFileSync(bin, `#!/bin/sh\n[ "$1" = --version ] && echo "tandem ${VERSION}"\nexit 0\n`);
  chmodSync(bin, 0o755);
  const dir = join(root, `v${VERSION}`);
  mkdirSync(dir);
  const asset = `tandem-${VERSION}-${SLUG}.tar.gz`;
  execFileSync('tar', ['-czf', join(dir, asset), '-C', stage, 'tandem']);
  const sha = createHash('sha256').update(readFileSync(join(dir, asset))).digest('hex');
  writeFileSync(join(dir, 'SHA256SUMS'), `${sha}  ${asset}\n`);
  return pathToFileURL(root).href;
}

async function update(releaseBase, extra = {}) {
  const workspace = tmp();
  const home = tmp();
  const env = {
    ...process.env, HOME: home, XDG_STATE_HOME: join(home, 'state'), TANDEM_RELEASE_BASE: releaseBase, ...extra,
  };
  if (!('TANDEM_NO_FETCH' in extra)) delete env.TANDEM_NO_FETCH;
  assert.equal((await runCli(['init', '--yes'], workspace, env)).code, 0);
  const result = await runCli(['update', '--yes', '--no-update-clis', '--no-commit'], workspace, env);
  const binary = join(home, 'state/tandem/bin', `${VERSION}-${SLUG}`, 'tandem/tandem');
  return { ...result, out: result.stdout + result.stderr, binary };
}

describe('update fetches the tandem binary', { skip: platform() === 'win32' }, () => {
  it('downloads and verifies the release for the installed version', async () => {
    const r = await update(release());
    assert.equal(r.code, 0, r.out);
    assert.ok(existsSync(r.binary), r.out);
  });

  it('reports a failed download without failing the update', async () => {
    const r = await update(pathToFileURL(tmp()).href);
    assert.equal(r.code, 0, r.out);
    assert.match(r.out, /tandem was not downloaded/);
    assert.ok(!existsSync(r.binary));
  });

  it('fetches nothing when told not to', async () => {
    const r = await update(release(), { TANDEM_NO_FETCH: '1' });
    assert.equal(r.code, 0, r.out);
    assert.ok(!existsSync(r.binary));
  });
});
