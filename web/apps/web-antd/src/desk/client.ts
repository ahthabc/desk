import type { Operator } from '@vben/stores';

type Method = 'GET' | 'POST' | 'PUT' | 'PATCH' | 'DELETE';
type State = {
  accessToken: string | null;
  accessCodes: string[];
  user: Operator | null;
  logoutPending: boolean;
};
type Grant = { accessToken: string };
type Challenge = { challengeToken: string; step: 'setup' | 'totp' };
type Setup = { challengeToken: string; secret: string; uri: string };

export class ApiError extends Error {
  status: number;
  constructor(status: number, text: string) {
    super(text);
    this.status = status;
  }
}

const messages: Record<string, string> = {
  forbidden: '没有此操作的权限',
  'already exists': '该记录已存在',
  'not found': '未找到记录，请刷新后再试',
  'session already closed': '会话已经结束，请刷新记录',
  'internal error': '服务暂时不可用，请稍后重试',
  'request too large': '提交内容过长',
  'invalid time range': '请选择有效的时间范围',
};

// Web Locks 串行处理同源标签页之间的 Cookie 轮换。
let queue: Promise<unknown> = Promise.resolve();
function withCookie<T>(operation: () => Promise<T>): Promise<T> {
  if (globalThis.navigator?.locks) return navigator.locks.request('desk-web-session', operation);
  const next = queue.then(operation, operation);
  queue = next.catch(() => {});
  return next;
}

// 同源标签页只共享一个随机登录标识或退出标记，不写入账号和凭据。
type Stamp = { read(): string; write(value: string): void };
export function createClient(state: State, send: typeof fetch, stamp?: Stamp) {
  let generation = 0;
  let owner = stamp?.read();
  state.logoutPending = owner === 'pending';

  function mark(value: string) {
    stamp?.write(value);
    owner = stamp?.read();
    state.logoutPending = value === 'pending';
  }

  function syncSession() {
    if (owner === stamp?.read()) return;
    clear();
    owner = stamp?.read();
    state.logoutPending = owner === 'pending';
  }

  function clear() {
    generation++;
    state.accessToken = null;
    state.accessCodes = [];
    state.user = null;
  }

  async function request<T>(path: string, method: Method, body?: unknown, token?: string): Promise<T> {
    let data;
    try {
      const response = await send('/api' + path, {
        method,
        credentials: 'same-origin',
        redirect: 'error',
        signal: AbortSignal.timeout(20_000),
        headers: {
          ...(token && { Authorization: 'Bearer ' + token }),
          ...(body !== undefined && { 'Content-Type': 'application/json' }),
        },
        body: body === undefined ? undefined : JSON.stringify(body),
      });
      data = await response.json();
      if (!response.ok || data.code !== 0) {
        const text = data.message || '操作失败';
        throw new ApiError(response.status, messages[text] ?? text);
      }
    } catch (error) {
      if (error instanceof ApiError) throw error;
      throw new Error('无法连接到 Desk 服务，请检查网络并重试');
    }
    return data.data;
  }

  const expired = () => new ApiError(401, '登录已失效，请重新登录');

  async function activate(grant: Grant, expected: number) {
    const [user, codes] = await Promise.all([
      request<Operator>('/user/info', 'GET', undefined, grant.accessToken),
      request<string[]>('/auth/codes', 'GET', undefined, grant.accessToken),
    ]);
    if (
      generation !== expected ||
      !codes.includes('admin:read') ||
      (state.user && (state.user.id !== user.id || state.user.role !== user.role))
    ) {
      throw expired();
    }
    state.accessToken = grant.accessToken;
    state.accessCodes = codes;
    state.user = user;
  }

  function check(expected: number) {
    syncSession();
    if (generation !== expected || state.logoutPending) throw expired();
  }

  // 调用方持有 Cookie 锁，直到重试返回。其他标签的轮换会立即作废先前的访问令牌。
  async function rotate(expected: number) {
    check(expected);
    try {
      const grant = await request<Grant>('/auth/refresh', 'POST', { client: 'web' });
      await activate(grant, expected);
    } catch (error) {
      if (expected === generation && error instanceof ApiError && error.status === 401) clear();
      throw error;
    }
  }
  function restore() {
    const expected = generation;
    return withCookie(() => rotate(expected));
  }

  async function api<T>(path: string, method: Method = 'GET', body?: unknown): Promise<T> {
    const expected = generation;
    const original = state.accessToken;
    async function attempt() {
      check(expected);
      if (!state.accessToken) throw expired();
      const data = await request<T>(path, method, body, state.accessToken);
      check(expected);
      return data;
    }
    if (!original) throw expired();
    try {
      return await attempt();
    } catch (error) {
      if (!(error instanceof ApiError) || error.status !== 401 || expected !== generation) throw error;
    }
    return withCookie(async () => {
      check(expected);
      // 同页请求可能已经续期。若另一个标签又轮换了 Cookie，这个新令牌也会失效。
      if (state.accessToken !== original) {
        try {
          return await attempt();
        } catch (error) {
          if (!(error instanceof ApiError) || error.status !== 401 || expected !== generation) throw error;
        }
      }
      await rotate(expected);
      try {
        return await attempt();
      } catch (error) {
        if (expected === generation && error instanceof ApiError && error.status === 401) clear();
        throw error;
      }
    });
  }

  async function signedIn(grant: Grant, expected: number) {
    if (expected !== generation) throw expired();
    mark(crypto.randomUUID());
    await activate(grant, expected);
  }

  function login(username: string, password: string) {
    return withCookie(async () => {
      const expected = generation;
      const result = await request<Grant | Challenge>('/auth/login', 'POST', {
        username,
        password,
        client: 'web',
      });
      if ('accessToken' in result) {
        await signedIn(result, expected);
        return null;
      }
      if (result.step === 'setup') {
        const setup = await request<Setup>('/auth/totp/setup', 'POST', {
          challengeToken: result.challengeToken,
        });
        return { ...setup, step: 'setup' as const };
      }
      return { step: 'totp' as const, challengeToken: result.challengeToken };
    });
  }

  function verify(step: Challenge['step'], challengeToken: string, code: string) {
    return withCookie(async () => {
      const expected = generation;
      const path = step === 'setup' ? '/auth/totp/activate' : '/auth/login/totp';
      await signedIn(await request<Grant>(path, 'POST', { challengeToken, code }), expected);
    });
  }

  function logout() {
    const previous = owner;
    clear();
    state.logoutPending = true;
    // 立即排队，避免新登录先写入 Cookie 后才执行旧登录的退出。
    return withCookie(async () => {
      if (previous !== stamp?.read()) {
        syncSession();
        state.logoutPending = stamp?.read() === 'pending';
        return;
      }
      mark('pending');
      try {
        await request('/auth/logout', 'POST', { client: 'web' });
      } catch (e) {
        if (!(e instanceof ApiError && e.status === 401)) throw e;
      }
      mark('signed-out');
    });
  }

  return { api, login, verify, logout, restore, syncSession };
}
