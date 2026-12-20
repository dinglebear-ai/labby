// Labby's events conformance upstream: the TypeScript SDK's own conformance
// events fixture (events.ts, vendored unchanged) served over Streamable HTTP.
import { serve } from '@hono/node-server';
import { createMcpHandler, McpServer } from '@modelcontextprotocol/server';
import { conformanceEvents, registerEventsControls } from './events';

function buildServer(): McpServer {
    const server = new McpServer(
        { name: 'labby-events-conformance-fixture', version: '1.0.0' },
        { capabilities: { tools: {} }, extensions: [conformanceEvents] }
    );
    registerEventsControls(server);
    return server;
}

const port = Number(process.env.PORT ?? '0');
const handler = createMcpHandler(buildServer);
serve(
    {
        port,
        hostname: '127.0.0.1',
        fetch: request =>
            new URL(request.url).pathname === '/mcp' ? handler.fetch(request) : new Response(null, { status: 404 })
    },
    info => console.log(`events fixture listening on http://127.0.0.1:${info.port}/mcp`)
);
