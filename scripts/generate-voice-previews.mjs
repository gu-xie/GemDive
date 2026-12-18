#!/usr/bin/env node
/**
 * Generates normalized, compressed bundled voice preview clips for every preset
 * in `ui/src/voices.ts` using Gemini Live (`gemini-live-1`).
 *
 * Usage:
 *   GEMINI_API_KEY=... node scripts/generate-voice-previews.mjs [--only Fola,Aoede]
 *
 * Requires Node 22+ (built-in fetch + WebSocket) and `ffmpeg` on PATH.
 */

import { execFileSync } from "node:child_process";
import { mkdirSync, readFileSync, statSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = dirname(fileURLToPath(import.meta.url));
const repoRoot = resolve(__dirname, "..");
const voicesTsPath = resolve(repoRoot, "ui/src/voices.ts");
const outDir = resolve(repoRoot, "ui/public/voices");

const INTERACTIONS_URL = "https://generativelanguage.googleapis.com/v1beta/interactions";
const LIVE_WS_URL = "wss://generativelanguage.googleapis.com/v1beta/interactions/live";
const SAMPLE_RATE = 24_000;
const BYTES_PER_SEC = SAMPLE_RATE * 2;
const CONCURRENCY = 4;

const apiKey = (process.env.GEMINI_API_KEY ?? "").trim();
if (!apiKey) {
  console.error("Missing GEMINI_API_KEY environment variable.");
  process.exit(1);
}

function parseVoices() {
  const src = readFileSync(voicesTsPath, "utf8");
  const matches = [...src.matchAll(/name:\s*"([A-Za-z0-9]+)"/g)];
  return matches.map((m) => m[1]);
}

function normalizeAndTrimPcm(rawBuf) {
  const sampleCount = Math.floor(rawBuf.length / 2);
  if (sampleCount === 0) return { pcm: Buffer.alloc(0), rawRms: 0, outRms: 0 };

  const samples = new Float32Array(sampleCount);
  let activeSumSq = 0;
  let activeCount = 0;
  let firstActive = -1;
  let lastActive = -1;

  for (let i = 0; i < sampleCount; i++) {
    const s = rawBuf.readInt16LE(i * 2) / 32768.0;
    samples[i] = s;
    const abs = Math.abs(s);
    if (abs > 0.005) {
      activeSumSq += s * s;
      activeCount++;
    }
    if (abs > 0.004) {
      if (firstActive === -1) firstActive = i;
      lastActive = i;
    }
  }

  if (activeCount === 0 || firstActive === -1) {
    return { pcm: Buffer.alloc(0), rawRms: 0, outRms: 0 };
  }

  const pad = Math.floor(SAMPLE_RATE * 0.04); // 40 ms padding
  const start = Math.max(0, firstActive - pad);
  const end = Math.min(sampleCount, lastActive + pad + 1);
  const rawRms = Math.sqrt(activeSumSq / activeCount);

  // Match gemdive-audio `normalize_pcm16le_preview`: target 0.24 RMS (-12.4 dBFS),
  // capped at 6x gain, soft-knee tanh limiter above 0.88 staying below 0.98.
  const gain = Math.min(6.0, 0.24 / Math.max(rawRms, 1e-4));
  const out = Buffer.alloc((end - start) * 2);
  let outSumSq = 0;
  for (let i = start; i < end; i++) {
    let v = samples[i] * gain;
    const abs = Math.abs(v);
    if (abs > 0.88) {
      const sign = v < 0 ? -1 : 1;
      v = sign * (0.88 + 0.1 * Math.tanh((abs - 0.88) / 0.1));
    }
    v = Math.max(-0.98, Math.min(0.98, v));
    outSumSq += v * v;
    out.writeInt16LE(Math.round(v * 32767), (i - start) * 2);
  }
  const outRms = Math.sqrt(outSumSq / (end - start));
  return { pcm: out, rawRms, outRms };
}

async function fetchVoicePcm(voice) {
  const createResp = await fetch(INTERACTIONS_URL, {
    method: "POST",
    headers: {
      "content-type": "application/json",
      "x-goog-api-key": apiKey,
    },
    body: JSON.stringify({
      model: "gemini-live-1",
      store: false,
      system_instruction: "Immediately say only 'Hello, I am Gem' aloud, then wait.",
      tools: [],
      generation_config: {
        audio_config: {
          input_stream: "audio/pcm;rate=16000",
          vad_mode: "auto",
        },
        speech_config: [{ voice, language: "en-US" }],
        thinking_level: "minimal",
      },
    }),
  });
  if (!createResp.ok) {
    const body = await createResp.text();
    throw new Error(`create failed (${createResp.status}): ${body.slice(0, 200)}`);
  }
  const created = await createResp.json();
  const id = created.id;
  const authToken = created.auth_token;
  const wsUrl = authToken
    ? `${LIVE_WS_URL}?auth_token=${encodeURIComponent(authToken)}`
    : LIVE_WS_URL;

  return new Promise((resolvePcm, rejectPcm) => {
    const ws = authToken
      ? new WebSocket(wsUrl)
      : new WebSocket(wsUrl, { headers: { "x-goog-api-key": apiKey } });
    const chunks = [];
    let totalBytes = 0;
    let lastSoundAt = 0;
    let settled = false;
    let sentGreet = false;

    const finish = (err) => {
      if (settled) return;
      settled = true;
      clearInterval(silenceTimer);
      clearTimeout(overallTimer);
      try {
        ws.close();
      } catch {}
      if (err) rejectPcm(err);
      else resolvePcm(Buffer.concat(chunks, totalBytes));
    };

    const silenceTimer = setInterval(() => {
      if (lastSoundAt > 0 && Date.now() - lastSoundAt >= 700) {
        finish();
      }
    }, 100);

    const overallTimer = setTimeout(() => {
      if (totalBytes > BYTES_PER_SEC * 0.2) finish();
      else finish(new Error("timed out waiting for audio"));
    }, 20_000);

    ws.addEventListener("open", () => {
      ws.send(JSON.stringify({ event_type: "interaction.connect", id }));
    });

    ws.addEventListener("message", async (ev) => {
      const raw = typeof ev.data === "string" ? ev.data : await ev.data.text();
      let msg;
      try {
        msg = JSON.parse(raw);
      } catch {
        return;
      }
      const kind = msg.event_type ?? msg.type;
      if (
        !sentGreet &&
        (kind === "interaction.created" ||
          kind === "interaction.connected" ||
          kind === "interaction.ready" ||
          kind === "session.ready")
      ) {
        sentGreet = true;
        ws.send(
          JSON.stringify({
            event_type: "input",
            content: [{ type: "text", text: "Greet me now." }],
          }),
        );
      } else if (
        kind === "output.audio.append" ||
        kind === "output.audio.delta" ||
        kind === "response.audio.delta"
      ) {
        const b64 = msg.data ?? msg.delta;
        if (!b64) return;
        const buf = Buffer.from(b64, "base64");
        for (let i = 0; i + 1 < buf.length; i += 2) {
          if (Math.abs(buf.readInt16LE(i)) > 128) {
            lastSoundAt = Date.now();
            break;
          }
        }
        if (lastSoundAt > 0) {
          chunks.push(buf);
          totalBytes += buf.length;
          if (totalBytes >= BYTES_PER_SEC * 5) finish();
        }
      } else if (kind === "error") {
        finish(new Error(msg.error?.message ?? msg.message ?? "live error"));
      }
    });

    ws.addEventListener("error", () => finish(new Error("websocket error")));
    ws.addEventListener("close", () => {
      if (totalBytes > BYTES_PER_SEC * 0.2) finish();
      else finish(new Error("socket closed before audio"));
    });
  });
}

function encodeM4a(pcm, outPath) {
  execFileSync(
    "ffmpeg",
    [
      "-y",
      "-hide_banner",
      "-loglevel",
      "error",
      "-f",
      "s16le",
      "-ar",
      String(SAMPLE_RATE),
      "-ac",
      "1",
      "-i",
      "pipe:0",
      "-c:a",
      "aac",
      "-b:a",
      "48k",
      "-movflags",
      "+faststart",
      outPath,
    ],
    { input: pcm },
  );
}

async function main() {
  const onlyIdx = process.argv.indexOf("--only");
  const allVoices = parseVoices();
  const filter =
    onlyIdx !== -1 && process.argv[onlyIdx + 1]
      ? new Set(process.argv[onlyIdx + 1].split(",").map((s) => s.trim().toLowerCase()))
      : null;
  const targets = filter ? allVoices.filter((v) => filter.has(v.toLowerCase())) : allVoices;

  mkdirSync(outDir, { recursive: true });
  console.log(`Generating ${targets.length} voice preview(s) into ${outDir}...`);

  let idx = 0;
  let totalSize = 0;
  const failures = [];

  async function worker() {
    while (idx < targets.length) {
      const voice = targets[idx++];
      try {
        const raw = await fetchVoicePcm(voice);
        const { pcm, rawRms, outRms } = normalizeAndTrimPcm(raw);
        if (pcm.length < BYTES_PER_SEC * 0.2) {
          throw new Error(`audio too short (${pcm.length} bytes)`);
        }
        const outPath = resolve(outDir, `${voice.toLowerCase()}.m4a`);
        encodeM4a(pcm, outPath);
        const size = statSync(outPath).size;
        totalSize += size;
        const ms = Math.round((pcm.length / BYTES_PER_SEC) * 1000);
        console.log(
          `  ok  ${voice.padEnd(14)} ${String(ms).padStart(4)} ms  rms ${rawRms.toFixed(3)} -> ${outRms.toFixed(3)}  ${(size / 1024).toFixed(1)} KB`,
        );
      } catch (err) {
        failures.push({ voice, err: String(err) });
        console.error(`  ERR ${voice}: ${err}`);
      }
    }
  }

  await Promise.all(Array.from({ length: Math.min(CONCURRENCY, targets.length) }, worker));
  console.log(`Done. Total size: ${(totalSize / 1024).toFixed(1)} KB, failures: ${failures.length}`);
  if (failures.length > 0) process.exit(1);
}

main();
