/**
 * Shared handle to the generated wasm-bindgen package.
 *
 * The wasm code is identical across targets; only the JS glue differs. Two
 * builds are shipped:
 *
 * - `js/pkg-node/` — `wasm-pack build --target nodejs` (synchronous, CommonJS),
 *   loaded lazily on Node via `wasm-module-node.ts` (the `.` entry point).
 * - `js/pkg-web/` — `wasm-pack build --target web` (async ESM), loaded in the
 *   browser via `web.ts` after `await init()` (the `mf4-rs/web` entry point).
 *
 * Both are gitignored build artifacts — they do not exist until
 * `npm run build:wasm` / `npm run build:wasm:web` has been run at least once.
 *
 * This module holds no target-specific loading logic so that bundling the web
 * entry never pulls in the Node `require` of `pkg-node`. The Node entry
 * registers a lazy loader via `registerWasmLoader`; the web entry sets the
 * resolved module directly via `setWasmModule`.
 */

export interface WasmMdf {
  free(): void;
  channelNames(): string[];
  groups(): unknown;
  group(name: string): unknown;
  channel(name: string, group?: string | number | null): unknown;
  read(name: string, group: string | number | null | undefined, window: unknown): unknown;
  readMany(names: string[], group: string | number | null | undefined, window: unknown): unknown;
  startTimeNs(): bigint | undefined;
  values(name: string, group: string | number | null | undefined, window: unknown): Float64Array;
  timeRange(name: string, group?: string | number | null): unknown;
  conversion(name: string, group?: string | number | null): unknown;
  attachments(): unknown;
  attachmentData(index: unknown): Uint8Array;
}

export interface WasmMdfConstructor {
  new (data: Uint8Array): WasmMdf;
  fromBytes(data: Uint8Array): WasmMdf;
}

export interface WasmMdfIndex {
  free(): void;
  attachments(): unknown;
  attachmentRange(index: unknown): Float64Array;
  attachmentFromBytes(index: unknown, bytes: Uint8Array): Uint8Array;
  byteRanges(name: string, group?: string | number | null): unknown;
  byteRangesForRecords(
    name: string,
    start_record: bigint,
    record_count: bigint,
    group?: string | number | null,
  ): unknown;
  channelNames(): string[];
  fileSize(): number;
  groups(): unknown;
  group(name: string): unknown;
  channel(name: string, group?: string | number | null): unknown;
  conversionRangesStep(
    name: string,
    group: string | number | null | undefined,
    with_master: boolean,
    ranges: unknown,
    fragments: unknown,
    raw?: boolean | null,
  ): WasmBuildStep;
  conversionRangesManyStep(
    names: string[],
    group: string | number | null | undefined,
    with_master: boolean,
    ranges: unknown,
    fragments: unknown,
    raw?: boolean | null,
  ): WasmBuildStep;
  readFromFragments(
    name: string,
    group: string | number | null | undefined,
    ranges: unknown,
    fragments: unknown,
    raw?: boolean | null,
  ): unknown;
  signalByteRanges(name: string, group?: string | number | null, withMaster?: boolean | null): unknown;
  startTimeNs(): bigint | undefined;
  conversionStep(
    name: string,
    group: string | number | null | undefined,
    ranges: unknown,
    fragments: unknown,
  ): { done: boolean; needed?: [number, number][]; conversion?: unknown };
  readWindowStep(
    name: string,
    group: string | number | null | undefined,
    window: unknown,
    ranges: unknown,
    fragments: unknown,
  ): WasmWindowStep;
  readManyStep(
    names: string[],
    group: string | number | null | undefined,
    window: unknown,
    ranges: unknown,
    fragments: unknown,
  ): { done: boolean; needed?: [number, number][]; signals?: unknown };
  valuesWindowStep(
    name: string,
    group: string | number | null | undefined,
    window: unknown,
    ranges: unknown,
    fragments: unknown,
  ): { done: boolean; needed?: [number, number][]; values?: Float64Array };
  timeRangeStep(
    name: string,
    group: string | number | null | undefined,
    ranges: unknown,
    fragments: unknown,
  ): { done: boolean; needed?: [number, number][]; range?: unknown };
  toJson(): string;
  validate(): void;
  valuesFromFragments(
    name: string,
    group: string | number | null | undefined,
    ranges: unknown,
    fragments: unknown,
    raw?: boolean | null,
  ): Float64Array;
}

export interface WasmMdfIndexConstructor {
  fromBytes(data: Uint8Array): WasmMdfIndex;
  fromJson(json: string): WasmMdfIndex;
  /**
   * Thin compatibility shim: re-marshals the whole `ranges`/`fragments`
   * arrays from JS on every call (`O(F)` copy per round). Prefer
   * `IndexBuilder`, which copies each fetched fragment into wasm memory
   * exactly once and keeps them across `step()` calls.
   */
  buildIndexStep(
    file_size: number,
    ranges: unknown,
    fragments: unknown,
  ): WasmBuildStep;
}

/**
 * Stateful, non-quadratic driver for an incremental range-fetched index
 * build (see `WasmMdfIndexConstructor.buildIndexStep` for the shim this
 * replaces). Fragments pushed via `push` are copied into wasm memory once and
 * kept in a sorted store across `step()` calls.
 */
export interface WasmIndexBuilder {
  free(): void;
  push(offset: number, bytes: Uint8Array): void;
  step(): WasmBuildStep;
}

export interface WasmIndexBuilderConstructor {
  new (file_size: number): WasmIndexBuilder;
}

/** One step of the incremental `buildIndexStep` index build. */
export interface WasmBuildStep {
  done: boolean;
  /** Finished index as JSON when `done` is true. */
  json?: string;
  /** `[[offset, length], ...]` of every range still needed when `done` is
   * false — the walk gathers them all in one pass so the driver can fetch them
   * as a batch. */
  needed?: [number, number][];
}

/** One step of a windowed read (`readWindowStep`). */
export interface WasmWindowStep {
  done: boolean;
  needed?: [number, number][];
  signal?: unknown;
  startRecord?: number;
  recordCount?: number;
}

export interface WasmMdfWriter {
  free(): void;
  addChannel(group_id: string, name: string, data_type: string): string;
  addChannelGroup(name?: string | null): string;
  addFloat32Channel(group_id: string, name: string): string;
  addFloatChannel(group_id: string, name: string): string;
  addIntChannel(group_id: string, name: string): string;
  addSintChannel(group_id: string, name: string): string;
  addStringChannel(group_id: string, name: string): string;
  addTimeChannel(group_id: string, name: string): string;
  finalize(): Uint8Array;
  finishDataBlock(group_id: string): void;
  initMdfFile(): void;
  setStartTime(abs_time_ns: bigint): void;
  setChannelGroupComment(group_id: string, comment: string): void;
  setTimeChannel(channel_id: string): void;
  addLinearConversion(channel_id: string, offset: number, factor: number): void;
  addValueToTextConversion(channel_id: string, mapping: unknown, default_text: string): void;
  addAttachment(
    file_name: string,
    data: Uint8Array,
    mime_type: string | undefined,
    comment: string | undefined,
    compress: boolean,
  ): number;
  startDataBlock(group_id: string): void;
  writeRecord(group_id: string, values: unknown): void;
  writeColumns(group_id: string, columns: unknown): void;
}

export interface WasmMdfWriterConstructor {
  new (): WasmMdfWriter;
}

export interface WasmModule {
  Mdf: WasmMdfConstructor;
  MdfIndex: WasmMdfIndexConstructor;
  MdfWriter: WasmMdfWriterConstructor;
  IndexBuilder: WasmIndexBuilderConstructor;
  /** In-memory column-oriented conversion; returns `{ bytes, report }`. */
  toColumnOriented(data: Uint8Array, options: unknown): { bytes: Uint8Array; report: unknown };
  /** Streaming column-oriented conversion over synchronous callbacks;
   * returns the report. */
  toColumnOrientedStream(
    size: number,
    read: (offset: number, length: number) => Uint8Array,
    write: (offset: number, bytes: Uint8Array) => void,
    options: unknown,
  ): unknown;
}

let cached: WasmModule | undefined;
let loader: (() => WasmModule) | undefined;

/**
 * Provide an already-resolved wasm module (used by the browser `web.ts`
 * entry after `await init()` has instantiated it).
 */
export function setWasmModule(module: WasmModule): void {
  cached = module;
}

/**
 * Register a lazy, synchronous loader for the wasm module (used by the Node
 * `wasm-module-node.ts` entry, which `require`s the `pkg-node` build on first
 * use). Kept out of this shared module so the web bundle never references it.
 */
export function registerWasmLoader(fn: () => WasmModule): void {
  loader = fn;
}

/**
 * Return the resolved wasm module, invoking the registered lazy loader on
 * first use if one is present.
 *
 * Throws a friendly error if no module has been provided yet — on Node that
 * means `pkg-node` failed to build; in the browser it means `init()` from
 * `mf4-rs/web` has not been awaited.
 */
export function getWasmModule(): WasmModule {
  if (cached) {
    return cached;
  }
  if (loader) {
    cached = loader();
    return cached;
  }
  throw new Error(
    "mf4-rs wasm module is not initialised. On Node, import from 'mf4-rs'; " +
      "in the browser, `await init()` from 'mf4-rs/web' before using the API.",
  );
}
