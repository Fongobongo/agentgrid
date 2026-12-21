// Run inside the DSH sandbox. Only this container's loopback sees the TCP
// listener. The mounted socket serves the proxy, never the OpenCode admin API.
const net = require('node:net');
const { spawn } = require('node:child_process');
const server = net.createServer(client => {
  const upstream = net.createConnection('/agentgrid-opencode.sock');
  client.on('error', () => upstream.destroy());
  upstream.on('error', () => client.destroy());
  client.on('close', () => upstream.destroy());
  upstream.on('close', () => client.destroy());
  client.pipe(upstream).pipe(client);
});
server.listen(0, '127.0.0.1', () => {
  const [bin, ...args] = process.argv.slice(1);
  process.env.AGENTGRID_DSH_BASE_URL = 'http://127.0.0.1:' + server.address().port + '/v1';
  const child = spawn(bin, args, { stdio: 'inherit' });
  for (const signal of ['SIGINT', 'SIGTERM']) {
    process.on(signal, () => child.kill(signal));
  }
  child.on('error', () => process.exit(127));
  child.on('exit', code => process.exit(code ?? 1));
});
