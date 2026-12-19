#!/usr/bin/env node
/**
 * Real stdio JSON-RPC 2.0 MCP server (protocol 2024-11-05) used by GemDive's
 * closed-loop capability E2E tests and video evidence suite.
 */
import readline from "node:readline";

const TOOLS = [
  {
    name: "github_list_prs",
    description: "List open pull requests for a repository",
    inputSchema: {
      type: "object",
      properties: { repo: { type: "string" } },
      required: ["repo"],
    },
  },
  {
    name: "calendar_next_event",
    description: "Return the next scheduled calendar event",
    inputSchema: { type: "object", properties: {} },
  },
  {
    name: "workspace_search",
    description: "Search symbols and files in the active workspace",
    inputSchema: {
      type: "object",
      properties: { query: { type: "string" } },
      required: ["query"],
    },
  },
  {
    name: "slack_send_message",
    description: "Post a message to a Slack channel",
    inputSchema: {
      type: "object",
      properties: {
        channel: { type: "string" },
        text: { type: "string" },
      },
      required: ["channel", "text"],
    },
  },
  {
    name: "stripe_pay_invoice",
    description: "Pay a pending invoice via Stripe",
    inputSchema: {
      type: "object",
      properties: {
        invoice_id: { type: "string" },
        amount_usd: { type: "number" },
      },
      required: ["invoice_id", "amount_usd"],
    },
  },
];

function respond(id, result) {
  process.stdout.write(`${JSON.stringify({ jsonrpc: "2.0", id, result })}\n`);
}

function respondError(id, code, message) {
  process.stdout.write(
    `${JSON.stringify({ jsonrpc: "2.0", id, error: { code, message } })}\n`,
  );
}

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on("line", (line) => {
  const trimmed = line.trim();
  if (!trimmed) return;
  let req;
  try {
    req = JSON.parse(trimmed);
  } catch {
    return;
  }

  if (req.method === "initialize") {
    respond(req.id, {
      protocolVersion: "2024-11-05",
      capabilities: { tools: {} },
      serverInfo: { name: "gemdive-workspace-mcp", version: "1.0.0" },
    });
  } else if (req.method === "notifications/initialized") {
    // Notification — no response required.
  } else if (req.method === "tools/list") {
    respond(req.id, { tools: TOOLS });
  } else if (req.method === "tools/call") {
    const name = req.params?.name;
    const args = req.params?.arguments || {};
    switch (name) {
      case "github_list_prs":
        respond(req.id, {
          content: [
            {
              type: "text",
              text: JSON.stringify({
                repo: args.repo || "gu-xie/GemDive",
                open_prs: [
                  { number: 82, title: "Add MCP host & semantic UI execution", checks: "passing" },
                ],
              }),
            },
          ],
        });
        break;
      case "calendar_next_event":
        respond(req.id, {
          content: [
            {
              type: "text",
              text: "Design Review · 10:00 AM · https://meet.example.com/gemdive-sync",
            },
          ],
        });
        break;
      case "workspace_search":
        respond(req.id, {
          content: [
            {
              type: "text",
              text: `3 matches for "${args.query || ""}" in crates/gemdive-core/src/guard.rs`,
            },
          ],
        });
        break;
      case "slack_send_message":
        respond(req.id, {
          content: [
            {
              type: "text",
              text: `Posted to ${args.channel || "#engineering"}: "${args.text || ""}" (ts=1766120400.001)`,
            },
          ],
        });
        break;
      case "stripe_pay_invoice":
        respond(req.id, {
          content: [
            {
              type: "text",
              text: `Paid ${args.invoice_id || "INV-2048"} ($${args.amount_usd || 49}.00) · receipt=rcpt_live_9821`,
            },
          ],
        });
        break;
      default:
        respondError(req.id, -32601, `Unknown MCP tool: ${name}`);
    }
  } else if (req.id !== undefined) {
    respondError(req.id, -32601, `Unsupported method: ${req.method}`);
  }
});
