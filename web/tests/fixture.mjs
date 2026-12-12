import { execFileSync, spawn } from 'node:child_process';
import { randomBytes, createHmac } from 'node:crypto';
import { once } from 'node:events';
import { existsSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:net';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { setTimeout as wait } from 'node:timers/promises';
import { chromium } from 'playwright';

export function otp(secret, offset = 0) {
  const bits = Array.from(secret, (ch) =>
    'ABCDEFGHIJKLMNOPQRSTUVWXYZ234567'.indexOf(ch).toString(2).padStart(5, '0'),
  ).join('');
  const key = Buffer.from(bits.match(/.{8}/g).map((byte) => parseInt(byte, 2)));
  const counter = Buffer.alloc(8);
  counter.writeBigUInt64BE(BigInt(Math.floor(Date.now() / 30000) + offset));
  const hash = createHmac('sha1', key).update(counter).digest();
  const n = hash.readUInt32BE(hash[19] & 15) & 0x7fffffff;
  return String(n % 1e6).padStart(6, '0');
}

export async function withServer(run) {
  const bin = resolve(import.meta.dirname, '../../server/bin/desk-server');
  const dir = mkdtempSync(join(tmpdir(), 'desk-e2e-'));
  const password = randomBytes(16).toString('hex');
  const server = createServer();
  const host = '127.0.0.1';
  let processHandle, browser, context;
  try {
    server.listen(0, host);
    await once(server, 'listening');
    const port = server.address().port;
    const origin = 'https://' + host + ':' + port;
    execFileSync(
      'openssl',
      [
        'req',
        '-x509',
        '-newkey',
        'rsa:2048',
        '-nodes',
        '-keyout',
        'key.pem',
        '-out',
        'cert.pem',
        '-days',
        '1',
        '-subj',
        '/CN=' + host,
      ],
      { cwd: dir, stdio: 'ignore' },
    );
    writeFileSync(
      join(dir, 'desk.yaml'),
      [
        'listen: ' + host + ':' + port,
        'origin: ' + origin,
        'data_dir: ' + JSON.stringify(join(dir, 'data')),
        'tls: {enabled: true, cert: cert.pem, key: key.pem}',
        'require_totp: true',
      ].join('\n'),
    );
    execFileSync(bin, ['admin', 'init'], { cwd: dir, input: password + '\n' });
    browser = await chromium.launch({
      channel: process.env.DESK_CHROME || (existsSync(chromium.executablePath()) ? undefined : 'chrome'),
    });
    context = await browser.newContext({
      ignoreHTTPSErrors: true,
      baseURL: origin,
      locale: 'zh-CN',
      viewport: { width: 1440, height: 900 },
    });
    context.setDefaultTimeout(6000);
    const page = await context.newPage();
    await new Promise((resolve) => server.close(resolve));
    processHandle = spawn(bin, ['serve'], { cwd: dir, stdio: 'inherit' });
    for (let i = 0; ; i++) {
      if (processHandle.exitCode !== null || i > 100) throw Error('desk-server 未就绪');
      if (await context.request.get('/').catch(() => null)) break;
      await wait(50);
    }
    const errors = [];
    context.on('weberror', (event) => errors.push(event.error().message));
    context.on('request', (req) => {
      if (!req.url().startsWith(origin + '/')) errors.push('非同源资源 ' + new URL(req.url()).origin);
    });
    try {
      await run({ context, page, dir, origin, password });
      if (errors.length) throw new Error(errors.join('\n'));
    } catch (e) {
      console.error('当前页面', page.url(), '脚本错误', errors);
      throw e;
    }
  } finally {
    if (server.listening) server.close();
    try {
      await context?.close();
      await browser?.close();
    } finally {
      if (processHandle && processHandle.exitCode === null && processHandle.signalCode === null) {
        const exit = once(processHandle, 'exit');
        processHandle.kill();
        await exit;
      }
      rmSync(dir, { recursive: true, force: true });
    }
  }
}
