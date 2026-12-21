// Template for the Node identity preload. adapter-dsh substitutes the
// placeholder values from `agentgrid_common::client_identity` at startup, so
// this file holds no second copy of the header set or the gateway hosts.
// Loaded through NODE_OPTIONS (--require) only for AgentRouter routes.
const IDENTITY_HEADERS = __IDENTITY_HEADERS__;
const AGENTROUTER_HOSTS = __AGENTROUTER_HOSTS__;
const ANTHROPIC_VERSION = __ANTHROPIC_VERSION__;

// The preload flag is needed only by this process. Remove it from the
// environment before DSH starts spawning project build/test tools, so their
// Node runtimes do not inherit it. `child_process.fork` also inherits
// process.execArgv, so clear the flag there as well.
const injectedFlag = process.env.AGENTGRID_DSH_ROO_REQUIRE || '';
if (injectedFlag) {
  const options = process.env.NODE_OPTIONS || '';
  const at = options.indexOf(injectedFlag);
  if (at !== -1) {
    const cleaned = (options.slice(0, at) + ' ' + options.slice(at + injectedFlag.length))
      .replace(/\s+/g, ' ')
      .trim();
    if (cleaned) process.env.NODE_OPTIONS = cleaned;
    else delete process.env.NODE_OPTIONS;
  }
  delete process.env.AGENTGRID_DSH_ROO_REQUIRE;
}
process.execArgv = process.execArgv.filter(
  (arg) => !arg.includes('agentrouter-identity.cjs'),
);

function isAgentRouter(url) {
  return AGENTROUTER_HOSTS.some((host) => url.includes(host));
}

function requestUrl(input) {
  if (typeof input === 'string') return input;
  if (input && typeof input.url === 'string') return input.url;
  if (input && typeof input.toString === 'function') return input.toString();
  return '';
}

const nativeFetch = globalThis.fetch;
if (typeof nativeFetch === 'function') {
  globalThis.fetch = (input, init = {}) => {
    if (!isAgentRouter(requestUrl(input))) return nativeFetch(input, init);
    const headers = new Headers(init.headers || (input && input.headers) || undefined);
    // DSH overwrites user-agent on every request, so always replace it; the
    // remaining identity headers are only filled when absent.
    for (const [name, value] of Object.entries(IDENTITY_HEADERS)) {
      if (name.toLowerCase() === 'user-agent' || !headers.has(name)) {
        headers.set(name, value);
      }
    }
    if (!headers.has('anthropic-version')) headers.set('anthropic-version', ANTHROPIC_VERSION);
    return nativeFetch(input, { ...init, headers });
  };
}
