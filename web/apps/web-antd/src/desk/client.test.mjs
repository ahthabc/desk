import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createClient } from './client.ts';

const user = { id: '12', username: 'ops', role: 'admin' };
const ok = (data) => Response.json({ code: 0, message: '', data });
const deny = () => Response.json({ code: 401, message: '过期', data: null }, { status: 401 });
function fixture(request) {
  const state = { accessToken: 'old', user, accessCodes: ['admin:read'] };
  const client = createClient(state, async (path, init) => {
    if (path === '/api/auth/codes') return ok(['admin:read']);
    return request(path, init);
  });
  return { state, client };
}

test('concurrent expired operations share a single cookie rotation and both receive data', async () => {
  let refresh = 0;
  const { client } = fixture((path, options) => {
    if (path === '/api/auth/refresh') {
      refresh++;
      assert.deepEqual(JSON.parse(options.body), { client: 'web' });
      assert.equal(options.credentials, 'same-origin');
      return ok({ accessToken: 'new' });
    }
    if (path === '/api/user/info') return ok(user);
    return options.headers.Authorization === 'Bearer new' ? ok(path) : deny();
  });
  assert.deepEqual(await Promise.all([client.api('/a'), client.api('/b')]), ['/api/a', '/api/b']);
  assert.equal(refresh, 1);
});

test('another login in the same browser cannot inherit a queued admin mutation', async () => {
  let writes = 0;
  const { client, state } = fixture((path) => {
    if (path === '/api/auth/refresh') return ok({ accessToken: 'different' });
    if (path === '/api/user/info') return ok({ ...user, id: '34' });
    writes++;
    return writes === 1 ? deny() : ok(null);
  });
  await assert.rejects(client.api('/admin/users/12', 'DELETE'));
  assert.equal(writes, 1);
  assert.equal(state.user, null);
  assert.equal(state.accessToken, null);
});

test('expired refresh ends the session, a permission denial does not', async () => {
  const { client, state } = fixture((path) =>
    path === '/api/forbidden'
      ? Response.json({ code: 403, message: 'forbidden' }, { status: 403 })
      : deny(),
  );
  await assert.rejects(client.api('/forbidden'), /权限/);
  assert.equal(state.user, user);
  await assert.rejects(client.api('/private'));
  assert.equal(state.user, null);
  assert.equal(state.accessToken, null);
  assert.deepEqual(state.accessCodes, []);
});

test('logout wins over a pending refresh and prevents access from being restored', async () => {
  const started = Promise.withResolvers();
  const rotated = Promise.withResolvers();
  const { client, state } = fixture((path) => {
    if (path === '/api/auth/refresh') {
      started.resolve();
      return rotated.promise;
    }
    if (path === '/api/user/info') return ok(user);
    if (path === '/api/auth/logout') return ok(null);
    return deny();
  });
  const request = assert.rejects(client.api('/private'));
  await started.promise;
  const logout = client.logout();
  rotated.resolve(ok({ accessToken: 'new' }));
  await Promise.all([request, logout]);
  assert.equal(state.user, null);
  assert.equal(state.accessToken, null);
});

function sessionStamp() {
  let value = 'original';
  return {
    read: () => value,
    write: (next) => {
      value = next;
    },
  };
}

test('failed logout is retriable after reload and cannot restore old credentials', async () => {
  const stamp = sessionStamp();
  let offline = true;
  const request = async (path) => {
    if (path === '/api/auth/logout') {
      if (offline) throw new Error('offline');
      return ok(null);
    }
    if (path === '/api/user/info') return ok(user);
    if (path === '/api/auth/codes') return ok(['admin:read']);
    return ok({ accessToken: 'still-usable' });
  };
  const state = { accessToken: 'old', user, accessCodes: [] };
  await assert.rejects(createClient(state, request, stamp).logout());
  assert.equal(state.logoutPending, true);
  offline = false;
  const next = { accessToken: null, user: null, accessCodes: [] };
  const reopened = createClient(next, request, stamp);
  await assert.rejects(reopened.restore());
  assert.equal(next.user, null);
  await reopened.logout();
  assert.equal(next.logoutPending, false);
});

test('a stale tab cannot sign out a different account', async () => {
  const stamp = sessionStamp();
  const state = { accessToken: 'old', user, accessCodes: [] };
  let signedOut = false;
  const client = createClient(
    state,
    async () => {
      signedOut = true;
      return ok(null);
    },
    stamp,
  );
  stamp.write('other-login');
  await client.logout();
  assert.equal(signedOut, false);
  assert.equal(state.user, null);
});

test('an old page response arriving after logout cannot start a new page of data', async () => {
  const result = Promise.withResolvers();
  const { client } = fixture((path) => (path === '/api/auth/logout' ? ok(null) : result.promise));
  const first = client.api('/admin/users?page=1');
  await client.logout();
  result.resolve(ok({ items: [user], total: 2 }));
  await assert.rejects(first);
});

test('two tabs can reauthorize at once without invalidating a pending retry', async () => {
  let version = 0;
  async function send(path, options) {
    if (path === '/api/auth/refresh') return ok({ accessToken: String(++version) });
    if (path === '/api/user/info') return ok(user);
    if (path === '/api/auth/codes') return ok(['admin:read']);
    if (options.headers.Authorization === 'Bearer 1') {
      await new Promise((resolve) => setTimeout(resolve, 10));
    }
    return options.headers.Authorization === 'Bearer ' + version ? ok('ready') : deny();
  }
  const tab = () => createClient({ accessToken: 'old', user, accessCodes: [] }, send);
  const a = tab(),
    b = tab();
  const data = await Promise.all([a.api('/one'), b.api('/two'), a.api('/three')]);
  assert.deepEqual(data, ['ready', 'ready', 'ready']);
});

test('logout during rotation is sent before a subsequent login', async () => {
  const started = Promise.withResolvers();
  const proceed = Promise.withResolvers();
  let cookie = 'first';
  const { client } = fixture((path) => {
    if (path === '/api/auth/refresh') {
      started.resolve();
      return proceed.promise;
    }
    if (path === '/api/auth/login') {
      cookie = 'second';
      return ok({ accessToken: 'second' });
    }
    if (path === '/api/auth/logout') {
      cookie = null;
      return ok(null);
    }
    if (path === '/api/user/info') return ok(user);
    return deny();
  });
  const first = assert.rejects(client.api('/private'));
  await started.promise;
  const leave = client.logout();
  const enter = client.login('ops', 'unused');
  proceed.resolve(ok({ accessToken: 'rotated' }));
  await Promise.all([first, leave, enter]);
  assert.equal(cookie, 'second');
});
