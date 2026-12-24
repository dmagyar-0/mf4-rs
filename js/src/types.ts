/**
 * The plain data types of the cross-language API contract, shared by `Mdf`
 * and `MdfIndex`. The Rust and Python APIs expose the same types with the
 * same fields in `snake_case` — see `docs/API.md`.
 */

import type { RangeSource } from "./range-source";

/** A decoded channel value: numeric, a big integer, text, raw bytes, or invalid (`null`). */
export type ChannelValue = number | string | bigint | Uint8Array | null;

/** A decoded channel paired with its group's time axis. */
export interface Signal {
  /** Channel name. */
  name: string;
  /** Physical unit. */
  unit?: string | null;
  /**
   * Master-channel values (seconds relative to the measurement start for a
   * time master). Empty when the group has no master, or when this channel
   * *is* the master (its `values` are the time axis).
   */
  timestamps: Float64Array;
  /** One value per record, conversions applied (`null` = invalid sample). */
  values: ChannelValue[];
}

/** Metadata of one channel. */
export interface ChannelInfo {
  name?: string | null;
  unit?: string | null;
  /** Channel comment (`##TX` text, or the raw `##MD` XML). */
  comment?: string | null;
  /**
   * Canonical data-type name, e.g. `"FloatLE"`, `"UnsignedIntegerLE"`,
   * `"StringUtf8"` — the same names `MdfWriter.addChannel` takes.
   */
  dataType: string;
  /** Width of the stored value in bits. */
  bitCount: number;
  /** The channel is its group's master (time) channel. */
  isMaster: boolean;
  /** Variable-length (VLSD) channel, e.g. strings. */
  isVlsd: boolean;
  /** The channel carries a conversion (applied by `read` / `values`). */
  hasConversion: boolean;
  /** The channel's signal source (`##SI` block), e.g. the ECU it comes from. */
  source?: SourceInfo | null;
}

/**
 * A signal or acquisition source (`##SI` block): the ECU, bus, I/O device,
 * tool or user that produced a channel or channel group.
 */
export interface SourceInfo {
  /** Source name, e.g. the ECU name. */
  name?: string | null;
  /** Tool-specific source path, e.g. the ECU or bus namespace. */
  path?: string | null;
  /** Source comment (`##TX` text, or the raw `##MD` XML). */
  comment?: string | null;
  /** `"OTHER"`, `"ECU"`, `"BUS"`, `"IO"`, `"TOOL"`, `"USER"` (`"UNKNOWN"` for an undefined value). */
  sourceType: string;
  /**
   * `"NONE"`, `"OTHER"`, `"CAN"`, `"LIN"`, `"MOST"`, `"FLEXRAY"`, `"K_LINE"`,
   * `"ETHERNET"`, `"USB"` (`"UNKNOWN"` for an undefined value).
   */
  busType: string;
  /** The source is simulated. */
  simulated: boolean;
}

/** Metadata of one channel group. */
export interface GroupInfo {
  name?: string | null;
  comment?: string | null;
  /** Number of records (samples per channel). */
  recordCount: number;
  /** Names of the group's named channels, in file order. */
  channelNames: string[];
  /** Name of the group's master (time) channel, local or MDF 4.2 remote. */
  masterChannel?: string | null;
  /** The group's channels, in file order. */
  channels: ChannelInfo[];
  /** The group's acquisition source (`##SI` block). */
  source?: SourceInfo | null;
}

/**
 * Select part of a channel. Use **either** a time window (`startTime` /
 * `endTime`, inclusive, in the master channel's unit — seconds relative to the
 * measurement start for a time master) **or** a record window
 * (`startRecord` / `recordCount`). Omitted bounds are open.
 */
export interface ReadWindow {
  startTime?: number;
  endTime?: number;
  startRecord?: number;
  recordCount?: number;
}

/** Options accepted by `read` / `values`. */
export interface ReadOptions extends ReadWindow {
  /**
   * The group to search, to disambiguate a channel name used by several
   * groups: a group name, or a position in `groups()` (0-based), which picks
   * one group when several share a name (or have none).
   */
  group?: string | number | null;
  /**
   * Return the values as stored in the file, without the channel's
   * conversion. `timestamps` (and a time window) stay physical.
   */
  raw?: boolean;
  /**
   * TypeScript only, `MdfIndex` only: read sample bytes from this source for
   * this one call instead of the index's bound source.
   */
  source?: RangeSource;
}

/**
 * A channel's conversion (raw -> physical value), fully resolved.
 *
 * `type` is one of `Identity`, `Linear`, `Rational`, `Algebraic`,
 * `TableLookupInterp`, `TableLookupNoInterp`, `RangeLookup`, `ValueToText`,
 * `RangeToText`, `TextToValue`, `TextToText`, `BitfieldText`. `values` holds
 * the block's parameters (`cc_val`): e.g. `[offset, factor]` for `Linear`
 * (`phys = values[0] + values[1] * raw`), the six rational coefficients, or
 * the table keys. `texts` / `refs` are keyed by the position in the block's
 * reference list; how they pair with `values` depends on `type` (MDF 4.1
 * §6.17) — for `ValueToText`, `values[i]` maps to `texts[i]` (or the nested
 * `refs[i]`) and index `values.length` is the default.
 */
export interface ConversionInfo {
  type: string;
  values: number[];
  precision: number;
  flags: number;
  /** `[min, max]` physical range, when `flags` bit 1 marks it valid. */
  physicalRange?: [number, number];
  /** Formula of an `Algebraic` conversion (variable `X`). */
  formula?: string;
  texts?: Record<string, string>;
  refs?: Record<string, ConversionInfo>;
  /** Default (fallback) conversion, when it is itself a conversion. */
  default?: ConversionInfo;
}

/** First and last master (time) value of a channel's group. */
export interface TimeRange {
  start: number;
  end: number;
}

/** Metadata of one file attachment (`##AT` block). */
export interface AttachmentInfo {
  /** File name (path) of the attached file. */
  fileName?: string;
  /** MIME content type, e.g. `"text/plain"`. */
  mimeType?: string;
  /** Attachment comment (`##TX` text, or the raw `##MD` XML). */
  comment?: string;
  /** The data is stored in the file; otherwise `fileName` names an external file. */
  embedded: boolean;
  /** The embedded data is zlib-compressed (`attachmentData` decompresses it). */
  compressed: boolean;
  /** Size of the original data in bytes. */
  originalSize: number;
  /** Number of bytes stored in the file (0 for an external attachment). */
  embeddedSize: number;
  /** MD5 checksum of the original data (lowercase hex), when the file has one. */
  md5?: string;
}

/** Options of `MdfWriter.addAttachment`. */
export interface AttachmentOptions {
  /** MIME content type, e.g. `"text/plain"`. */
  mimeType?: string;
  comment?: string;
  /** Store the data zlib-compressed (default `false`). */
  compress?: boolean;
}

/** A `[offset, length]` byte span into the source MDF file. */
export type ByteRange = [number, number];
