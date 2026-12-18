/**
 * `##SI` sources: `ChannelInfo.source` / `GroupInfo.source` read the same
 * through `Mdf` and every `MdfIndex` build (in-memory, JSON, and the lazy
 * range-fetched build that only fetches metadata).
 *
 * The writer has no source API, so the fixture appends `##TX` + `##SI`
 * blocks to a writer-built file and patches the `cn_si_source` /
 * `cg_si_acq_source` links (link 3 of `##CN` and `##CG`, byte 48).
 */

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

import { BytesRangeSource, Mdf, MdfIndex, MdfWriter, type SourceInfo } from "../src/index";

const contract = JSON.parse(
  readFileSync(join(__dirname, "..", "..", "..", "docs", "api-contract.json"), "utf8"),
) as { types: Record<string, { fields: string[] }> };
const camel = (s: string): string => s.replace(/_([a-z])/g, (_, c: string) => c.toUpperCase());

const SOURCE_LINK = 48;

function textBlock(text: string): Uint8Array {
  const body = new TextEncoder().encode(text);
  const len = 24 + Math.ceil((body.length + 1) / 8) * 8;
  const b = new Uint8Array(len);
  const v = new DataView(b.buffer);
  b.set(new TextEncoder().encode("##TX"), 0);
  v.setBigUint64(8, BigInt(len), true);
  b.set(body, 24);
  return b;
}

function sourceBlock(name: bigint, path: bigint, type: number, bus: number, flags: number): Uint8Array {
  const b = new Uint8Array(56);
  const v = new DataView(b.buffer);
  b.set(new TextEncoder().encode("##SI"), 0);
  v.setBigUint64(8, 56n, true);
  v.setBigUint64(16, 3n, true);
  v.setBigUint64(24, name, true);
  v.setBigUint64(32, path, true);
  b[48] = type;
  b[49] = bus;
  b[50] = flags;
  return b;
}

/** Offset of the 8-aligned `id` block whose name link (`nameLink`) reads `name`. */
function findBlock(bytes: Uint8Array, id: string, nameLink: number, name: string): number {
  const v = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const tag = new TextEncoder().encode(id);
  for (let at = 0; at + 64 <= bytes.length; at += 8) {
    if (!tag.every((c, i) => bytes[at + i] === c)) continue;
    const text = Number(v.getBigUint64(at + nameLink, true));
    if (text === 0 || text + 24 > bytes.length) continue;
    const raw = bytes.subarray(text + 24, text + Number(v.getBigUint64(text + 8, true)));
    if (new TextDecoder().decode(raw.subarray(0, raw.indexOf(0))) === name) return at;
  }
  throw new Error(`${id} ${name} not found`);
}

function buildFile(corruptPlain = false): Uint8Array {
  const w = new MdfWriter();
  w.initMdfFile();
  const g = w.addChannelGroup("Engine");
  w.addTimeChannel(g, "Time");
  w.addFloatChannel(g, "Speed");
  w.addFloatChannel(g, "Plain");
  w.startDataBlock(g);
  for (let i = 0; i < 10; i++) w.writeRecord(g, [i * 0.1, i, -i]);
  w.finishDataBlock(g);
  const base = w.finalize();
  w.dispose();

  const blocks: Uint8Array[] = [];
  let end = Math.ceil(base.length / 8) * 8;
  const append = (block: Uint8Array): bigint => {
    const at = end;
    blocks.push(block);
    end += block.length;
    return BigInt(at);
  };
  const ecu = append(sourceBlock(append(textBlock("Engine_ECU")), append(textBlock("CAN1")), 1, 2, 0));
  const tool = append(sourceBlock(append(textBlock("Logger")), 0n, 4, 0, 1));
  // A source whose name `##TX` claims to run far past the end of the file.
  const longText = textBlock("cut short");
  new DataView(longText.buffer).setBigUint64(8, 1n << 30n, true);
  const corrupt = append(sourceBlock(append(longText), 0n, 1, 0, 0));

  const out = new Uint8Array(end);
  out.set(base);
  let at = Math.ceil(base.length / 8) * 8;
  for (const block of blocks) {
    out.set(block, at);
    at += block.length;
  }
  const v = new DataView(out.buffer);
  v.setBigUint64(findBlock(out, "##CN", 40, "Speed") + SOURCE_LINK, ecu, true);
  v.setBigUint64(findBlock(out, "##CG", 40, "Engine") + SOURCE_LINK, tool, true);
  if (corruptPlain) v.setBigUint64(findBlock(out, "##CN", 40, "Plain") + SOURCE_LINK, corrupt, true);
  return out;
}

test("every reader reports channel and group sources", async () => {
  const bytes = buildFile();
  const ecu: SourceInfo = { name: "Engine_ECU", path: "CAN1", sourceType: "ECU", busType: "CAN", simulated: false };
  const tool: SourceInfo = { name: "Logger", sourceType: "TOOL", busType: "NONE", simulated: true };

  const mdf = Mdf.fromBytes(bytes);
  const speed = mdf.channel("Speed")!.source!;
  assert.deepEqual(
    Object.keys(speed).sort(),
    contract.types.SourceInfo!.fields.map(camel).sort(),
    "SourceInfo fields",
  );
  assert.equal(speed.name, ecu.name);
  assert.equal(speed.path, ecu.path);
  assert.equal(speed.sourceType, ecu.sourceType);
  assert.equal(speed.busType, ecu.busType);
  assert.equal(speed.simulated, false);
  assert.equal(speed.comment ?? null, null);
  assert.equal(mdf.channel("Plain")!.source ?? null, null);
  const group = mdf.group("Engine")!.source!;
  assert.equal(group.name, tool.name);
  assert.equal(group.path ?? null, null);
  assert.equal(group.sourceType, tool.sourceType);
  assert.equal(group.simulated, true);

  const index = MdfIndex.fromBytes(bytes);
  const readers = {
    index,
    fromJson: MdfIndex.fromJson(index.toJson(), new BytesRangeSource(bytes)),
    lazy: await MdfIndex.fromRangeSource(new BytesRangeSource(bytes)),
  };
  for (const [label, reader] of Object.entries(readers)) {
    assert.deepEqual(reader.groups(), mdf.groups(), `${label}: groups`);
    assert.deepEqual(reader.channel("Speed"), mdf.channel("Speed"), `${label}: channel`);
    assert.deepEqual(reader.group("Engine"), mdf.group("Engine"), `${label}: group`);
  }
  mdf.dispose();
});

test("a source whose text runs past the file end reads as none and the lazy build finishes", async () => {
  const bytes = buildFile(true);
  const mdf = Mdf.fromBytes(bytes);
  assert.equal(mdf.channel("Plain")!.source ?? null, null);
  const lazy = await MdfIndex.fromRangeSource(new BytesRangeSource(bytes));
  assert.deepEqual(lazy.groups(), mdf.groups());
  assert.equal(lazy.channel("Plain")!.source ?? null, null);
  mdf.dispose();
});
