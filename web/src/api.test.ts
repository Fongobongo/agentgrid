import { describe, it, expect, vi, afterEach } from 'vitest';
import { ApiError, reqOk, getJson, postJson, getTaskEvents } from './api';

// Response/Request are global in the vitest node environment (Node 22).

describe('reqOk', () => {
  it('passes an OK response through untouched', async () => {
    const r = new Response('{"a":1}', { status: 200 });
    await expect(reqOk(r)).resolves.toBe(r);
  });

  it('throws ApiError carrying the status for non-OK', async () => {
    vi.stubGlobal('location', { origin: 'http://localhost' });
    const r = new Response('nope', { status: 409 });
    const e = await reqOk(r).catch((e) => e);
    expect(e).toBeInstanceOf(ApiError);
    expect(e.status).toBe(409);
    expect(e.message).toContain('409');
  });
});

describe('getJson / postJson', () => {
  afterEach(() => vi.unstubAllGlobals());

  it('getJson parses the body of a 200', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => new Response('{"id":"t1"}', { status: 200 })));
    await expect(getJson<{ id: string }>('/v1/tasks/t1')).resolves.toEqual({ id: 't1' });
  });

  it('getJson throws ApiError on 404 (no body parse)', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => new Response('', { status: 404 })));
    const e: unknown = await getJson('/v1/tasks/nope').catch((e) => e);
    expect(e).toBeInstanceOf(ApiError);
    expect((e as ApiError).status).toBe(404);
  });

  it('postJson sends JSON with content-type and parses the reply', async () => {
    const f = vi.fn(async () => new Response('{"ok":true}', { status: 200 }));
    vi.stubGlobal('fetch', f);
    await expect(postJson<{ ok: boolean }>('/v1/tasks', { prompt: 'x' })).resolves.toEqual({ ok: true });
    const init = (f.mock.calls[0] as unknown[])[1] as RequestInit;
    expect(init.method).toBe('POST');
    expect((init.headers as Record<string, string>)['Content-Type']).toBe('application/json');
    expect(init.body).toBe(JSON.stringify({ prompt: 'x' }));
  });
});

describe('getTaskEvents', () => {
  afterEach(() => vi.unstubAllGlobals());

  // Plan 6.7 (#579): cursor wins, else tail, else plain listing.
  it('builds after_ingest / tail / plain query strings', async () => {
    const urls: string[] = [];
    const f = vi.fn(async (url: string) => {
      urls.push(url);
      return new Response('[]', { status: 200 });
    });
    vi.stubGlobal('fetch', f);
    await getTaskEvents('t1', 42);
    await getTaskEvents('t1', 0, 500);
    await getTaskEvents('t1', 7, 500);
    await getTaskEvents('t1');
    expect(urls).toEqual([
      '/v1/tasks/t1/events?after_ingest=42',
      '/v1/tasks/t1/events?tail=500',
      '/v1/tasks/t1/events?after_ingest=7',
      '/v1/tasks/t1/events',
    ]);
  });
});

describe('project push mode', () => {
  afterEach(() => vi.unstubAllGlobals());

  it('saves destination and approval together and rejects incomplete responses', async () => {
    const { projectPushSettings } = await import('./api');
    const data = {mode: 'branch', approval: 'manual'} as const;
    const fetch = vi.fn().mockResolvedValueOnce(Response.json(data))
      .mockResolvedValueOnce(Response.json({mode: 'branch'}));
    vi.stubGlobal('fetch', fetch);
    expect(await projectPushSettings('my repo', data)).toEqual(data);
    expect(fetch).toHaveBeenLastCalledWith('/v1/projects/my%20repo/push-settings',
      expect.objectContaining({ method: 'PUT', body: JSON.stringify(data) }));
    await expect(projectPushSettings('demo')).rejects.toThrow('Unknown project publication settings');
  });

  it('loads the project mode and saves a JSON string', async () => {
    const { projectPushMode } = await import('./api');
    const fetch = vi.fn().mockResolvedValueOnce(new Response('"default"'))
      .mockResolvedValueOnce(new Response('"branch"'));
    vi.stubGlobal('fetch', fetch);
    expect(await projectPushMode('my repo')).toBe('default');
    expect(await projectPushMode('my repo', 'branch')).toBe('branch');
    expect(fetch).toHaveBeenLastCalledWith('/v1/projects/my%20repo/push-mode',
      expect.objectContaining({ method: 'PUT', body: '"branch"' }));
  });

  it('rejects an unknown mode', async () => {
    const { projectPushMode } = await import('./api');
    vi.stubGlobal('fetch', vi.fn(async () => new Response('"unknown"')));
    await expect(projectPushMode('demo')).rejects.toThrow('Unknown project push mode');
  });
});

describe('project plan selection', () => {
  afterEach(() => vi.unstubAllGlobals());
  it('clears stale discoveries when saving a new selection', async () => {
    const { projectPlans } = await import('./api');
    const data = {revision:'id:1', manual:[], scan:{paths:['old.md'], missing:[], truncated:false}};
    const fetch = vi.fn().mockResolvedValueOnce(Response.json(data)).mockResolvedValueOnce(Response.json(data));
    vi.stubGlobal('fetch', fetch);
    const saved = await projectPlans('my repo');
    await projectPlans('my repo', {...saved, manual:['release/now.md', 'future.txt']});
    expect(fetch).toHaveBeenLastCalledWith('/v1/projects/my%20repo/plans',
      expect.objectContaining({method:'PUT',body:JSON.stringify({revision:'id:1',manual:['release/now.md','future.txt'],scan:null})}));
  });
});
