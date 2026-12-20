import { timingSafeEqual } from "node:crypto";
import pkg from "../package.json" with { type: "json" };
import { HarborAiEngine } from "./engine.ts";

export const HARBOR_AI_VERSION: string = pkg.version;

interface HandshakePayload {
  harborUrl: string;
  token: string;
  apiKey: string;
  apiBaseUrl?: string;
  dbPath: string;
  sessionCachePath?: string;
}

function verifyTokenHeader(req: Request, expectedToken: string): boolean {
  const provided = req.headers.get("x-harbor-ai-token");
  if (!provided) return false;
  const a = Buffer.from(provided, "utf8");
  const b = Buffer.from(expectedToken, "utf8");
  if (a.length !== b.length) return false;
  return timingSafeEqual(a, b);
}

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json; charset=utf-8" },
  });
}

async function readBootstrapHandshake(): Promise<HandshakePayload> {
  const chunks: Buffer[] = [];
  for await (const chunk of Bun.stdin.stream()) {
    chunks.push(Buffer.from(chunk));
    const merged = Buffer.concat(chunks).toString("utf8");
    const nl = merged.indexOf("\n");
    if (nl >= 0) {
      return JSON.parse(merged.slice(0, nl)) as HandshakePayload;
    }
  }
  const all = Buffer.concat(chunks).toString("utf8").trim();
  if (!all) {
    throw new Error("Missing stdin bootstrap JSON frame");
  }
  return JSON.parse(all) as HandshakePayload;
}

async function run(): Promise<void> {
  const args = process.argv.slice(2);
  if (args.includes("--version") || args.includes("-V")) {
    process.stdout.write(`harbor-ai v${HARBOR_AI_VERSION}\n`);
    process.exit(0);
  }

  const init = await readBootstrapHandshake();
  const engine = await HarborAiEngine.open({
    harborUrl: init.harborUrl,
    token: init.token,
    apiKey: init.apiKey,
    apiBaseUrl: init.apiBaseUrl,
    dbPath: init.dbPath,
    sessionCachePath: init.sessionCachePath,
  });

  let shuttingDown = false;
  const encoder = new TextEncoder();

  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    idleTimeout: 255,
    async fetch(req: Request): Promise<Response> {
      if (!verifyTokenHeader(req, init.token)) {
        return jsonResponse({ error: "Unauthorized" }, 401);
      }

      const url = new URL(req.url);

      if (req.method === "GET" && url.pathname === "/health") {
        return jsonResponse({
          ok: true,
          version: HARBOR_AI_VERSION,
          running: engine.getSession().running,
        });
      }

      if (req.method === "GET" && url.pathname === "/session") {
        return jsonResponse(engine.getSession());
      }

      if (req.method === "POST" && url.pathname === "/messages") {
        try {
          const body = (await req.json()) as { prompt?: string; thinking?: boolean };
          const session = await engine.sendMessage(
            String(body.prompt ?? ""),
            Boolean(body.thinking),
          );
          return jsonResponse(session);
        } catch (err) {
          return jsonResponse(
            { error: err instanceof Error ? err.message : String(err) },
            400,
          );
        }
      }

      if (req.method === "POST" && url.pathname === "/approvals") {
        try {
          const body = (await req.json()) as {
            approval_id?: string;
            approved?: boolean;
          };
          const session = await engine.resolveApproval(
            String(body.approval_id ?? ""),
            Boolean(body.approved),
          );
          return jsonResponse(session);
        } catch (err) {
          return jsonResponse(
            { error: err instanceof Error ? err.message : String(err) },
            400,
          );
        }
      }

      if (req.method === "POST" && url.pathname === "/stop") {
        await engine.stop();
        return jsonResponse({ ok: true });
      }

      if (req.method === "POST" && url.pathname === "/clear") {
        const session = await engine.clear();
        return jsonResponse(session);
      }

      if (req.method === "GET" && url.pathname === "/events") {
        let unsubscribe: (() => void) | undefined;
        let heartbeat: ReturnType<typeof setInterval> | undefined;
        const stream = new ReadableStream<Uint8Array>({
          start(controller) {
            controller.enqueue(
              encoder.encode(
                `data: ${JSON.stringify({
                  type: "session_snapshot",
                  session: engine.getSession(),
                })}\n\n`,
              ),
            );
            unsubscribe = engine.subscribe((event) => {
              try {
                controller.enqueue(encoder.encode(`data: ${JSON.stringify(event)}\n\n`));
              } catch {
                unsubscribe?.();
              }
            });
            heartbeat = setInterval(() => {
              try {
                controller.enqueue(encoder.encode(": keep-alive\n\n"));
              } catch {
                if (heartbeat) clearInterval(heartbeat);
              }
            }, 15_000);
          },
          cancel() {
            if (heartbeat) clearInterval(heartbeat);
            unsubscribe?.();
          },
        });
        return new Response(stream, {
          status: 200,
          headers: {
            "content-type": "text/event-stream; charset=utf-8",
            "cache-control": "no-cache",
            connection: "keep-alive",
          },
        });
      }

      if (req.method === "POST" && url.pathname === "/shutdown") {
        if (!shuttingDown) {
          shuttingDown = true;
          setTimeout(async () => {
            await engine.close();
            server.stop(true);
            process.exit(0);
          }, 20);
        }
        return jsonResponse({ ok: true });
      }

      return jsonResponse({ error: "Not found" }, 404);
    },
  });

  const shutdownCleanly = async () => {
    if (shuttingDown) return;
    shuttingDown = true;
    await engine.close();
    server.stop(true);
    process.exit(0);
  };

  process.on("SIGTERM", () => void shutdownCleanly());
  process.on("SIGINT", () => void shutdownCleanly());

  process.stdout.write(
    `${JSON.stringify({
      ready: true,
      port: server.port,
      version: HARBOR_AI_VERSION,
    })}\n`,
  );
}

if (import.meta.main) {
  run().catch((err) => {
    process.stderr.write(
      `harbor-ai fatal: ${err instanceof Error ? err.stack || err.message : String(err)}\n`,
    );
    process.exit(1);
  });
}
