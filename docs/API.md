# mf4-rs API

One API, three languages. The Rust crate, the Python package (`mf4_rs`) and
the TypeScript package (`mf4-rs`) expose the same classes, methods, types and
behaviour. This page is the specification; [`api-contract.json`](api-contract.json)
is the same contract in machine-readable form, and a test in each language
fails when a binding and the contract disagree (see [Keeping it in sync](#keeping-it-in-sync)).

## The rules

1. **Same names.** Names are written `snake_case` in Rust and Python and
   `camelCase` in TypeScript (`time_range` / `timeRange`). Nothing else differs.
2. **Everything is addressed by name** — channel names, optionally narrowed by
   a group. A group is given by its name or, where names cannot tell groups
   apart (several groups with the same name, or none, repeating channel
   names), by its position in `groups` (0-based). There are no numeric
   channel indices.
3. **Two readers, one reading API.** `Mdf` reads a whole file; `MdfIndex` reads
   lazily from a file or URL. Every reading method exists on both with the same
   arguments and the same results.
4. **`read` returns a `Signal`** (values + timestamps); **`values` returns plain
   `float64` numbers** (invalid or non-numeric samples are `NaN`).
5. **One error rule.** Metadata lookups (`group`, `channel`) return *nothing*
   for an unknown name. Data operations (`read`, `values`, `time_range`,
   `conversion`, `byte_ranges`) fail with a *channel not found* error. In Rust
   the other failures have kinds too: `MdfError::InvalidFile`, `InvalidIndex`,
   `Unsupported`, `InvalidArgument`, `Http` (with the status), `Json` and
   `IOError`. A damaged file can also give `FileIdentifierError` (not an MDF
   file), `TooShortBuffer` (cut off), `BlockIDError`, `BlockLinkError`,
   `ConversionChainTooDeep` or `ConversionChainCycle`. Python and TypeScript
   report them all as one error with the text of the core. Arguments of a wrong
   type or range are refused by each binding itself, with its language's own
   errors (`TypeError`, `RangeError`, `OverflowError`, …).

The only differences between languages are the ones the language forces:

| | Rust | Python | TypeScript |
|---|---|---|---|
| Zero-argument accessors (`groups`, `channel_names`, `start_time_ns`, `attachments`, `file_size`, `source`) | method | property | method |
| Optional arguments | passed explicitly: `None`, `Some("group")`, or `&ReadOptions` | keyword arguments | a `ReadOptions` object |
| A group argument (`group`) | `impl Into<GroupRef>`: `None`, `Some("Engine")`, `"Engine"`, or a position `2usize` | `str`, `int` or `None` | `string`, `number` or `undefined` |
| "nothing" | `None` | `None` | `undefined` (`null` for `conversion`) |
| Arrays | `Vec<f64>` | `numpy.ndarray` | `Float64Array` |
| `MdfIndex` reads | blocking | blocking (GIL released) | `async` |
| Errors | `MdfError` | `MdfException` | `Error` |
| Channel not found | `MdfError::ChannelNotFound` | `ChannelNotFoundError` | `ChannelNotFoundError` |

## At a glance

**Rust**

```rust
use mf4_rs::{Mdf, MdfIndex, ReadOptions};

let mdf = Mdf::from_file("recording.mf4")?;
for group in mdf.groups()? {
    println!("{:?}: {} records, {:?}", group.name, group.record_count, group.channel_names);
}
let speed = mdf.read("Speed", None)?;                            // Signal
let both = mdf.read_many(&["Speed", "RPM"], None)?;              // Vec<Signal>
let rpm = mdf.values("RPM", &ReadOptions::new().group("Engine"))?;
let part = mdf.read("Speed", &ReadOptions::new().time(Some(1.0), Some(2.5)))?;

let index = MdfIndex::from_url("https://host/recording.mf4")?;   // metadata only
let speed = index.read("Speed", None)?;                          // range requests happen now
```

**Python**

```python
import mf4_rs

mdf = mf4_rs.Mdf.from_file("recording.mf4")
for group in mdf.groups:
    print(group.name, group.record_count, group.channel_names)
speed = mdf.read("Speed")                         # Signal
both = mdf.read_many(["Speed", "RPM"])            # list of Signal
rpm = mdf.values("RPM", group="Engine")           # numpy float64
part = mdf.read("Speed", start_time=1.0, end_time=2.5)
speed.to_series()                                 # pandas Series, datetime index

index = mf4_rs.MdfIndex.from_url("https://host/recording.mf4")   # metadata only
speed = index.read("Speed")                       # range requests happen now
```

**TypeScript**

```ts
import { Mdf, MdfIndex } from "mf4-rs";

const mdf = await Mdf.fromFile("recording.mf4");
for (const group of mdf.groups()) {
  console.log(group.name, group.recordCount, group.channelNames);
}
const speed = mdf.read("Speed");                           // Signal
const both = mdf.readMany(["Speed", "RPM"]);               // Signal[]
const rpm = mdf.values("RPM", { group: "Engine" });        // Float64Array
const part = mdf.read("Speed", { startTime: 1.0, endTime: 2.5 });

const index = await MdfIndex.fromUrl("https://host/recording.mf4");  // metadata only
const lazySpeed = await index.read("Speed");               // range requests happen now
```

## Reading: `Mdf` and `MdfIndex`

| | `Mdf` | `MdfIndex` |
|---|---|---|
| Holds | the whole file (memory-mapped / in memory) | metadata only; a JSON-serialisable index |
| Reads from | itself | its `source` — a file path or URL — fetching only the bytes a call needs |
| Use it for | local files | remote files, huge files, repeated access through a saved index |

### Opening

| Contract | `Mdf` | `MdfIndex` | Notes |
|---|---|---|---|
| `from_file(path)` | ✓ | ✓ | TypeScript: Node only. For `MdfIndex` the file becomes the source. Rust and Python map the file into memory: it must not be modified or truncated while the `Mdf` is open or an index reads it (values can change, and a truncation can terminate the process). Replacing it by a rename is safe. |
| `from_bytes(data)` | ✓ | ✓ | Python and Rust `MdfIndex`: no source is attached; TypeScript binds the bytes as the source. |
| `from_url(url)` | ✓ downloads the whole file | ✓ fetches **only metadata**; the URL becomes the source | Rust needs the `http` feature. |
| `from_json(json)` | | ✓ | Reload a serialised index. The source is not part of the JSON. |
| `load(path)` | | ✓ | `from_json` from a file. TypeScript: Node only. |

### Metadata

| Contract | Returns | |
|---|---|---|
| `groups` | list of `GroupInfo` | Every channel group, in file order. |
| `channel_names` | list of names | Every named channel across all groups (duplicates kept). |
| `start_time_ns` | integer or nothing | Measurement start, nanoseconds since the Unix epoch. A file can say that it holds local time without a zone (as asammdf writes for a start time without one); that time is then given as if it were UTC. |
| `group(name)` | `GroupInfo` or nothing | First group with that name. In a column-oriented file the per-signal groups of a source group are merged back into it, time channel first, so the answer matches the source file's. (Groups are merged when they share a time axis, or are untimed one-channel groups; two same-named source groups that share a time axis, or same-named untimed one-channel groups, therefore come back as one.) |
| `channel(name, group?)` | `ChannelInfo` or nothing | First channel with that name; `group` (a name or a position, see `ReadOptions.group`) restricts the search. |

### Data

| Contract | Returns | |
|---|---|---|
| `read(name, options?)` | `Signal` | Values with conversions applied (unless `raw`), paired with the group's time axis. |
| `read_many(names, options?)` | list of `Signal` | One `Signal` per name, in order, as `read` would return them with the same `options`. A time axis shared by several of the channels is read once, a time window searched once per time axis, and on `MdfIndex` over a URL every byte range of the batch is fetched concurrently. Fails with *channel not found* before reading anything if any name is unknown. Prefer it to a loop of `read` when reading several signals. |
| `values(name, options?)` | `float64` array | Just the numbers — no timestamps. Conversions applied unless `raw`. Invalid and non-numeric samples are `NaN`. |
| `time_range(name, group?)` | `TimeRange` or nothing | First and last master (time) value of the channel's group; nothing for an empty group, an error for a non-empty group without a master. On `MdfIndex` this reads two records. |
| `conversion(name, group?)` | `ConversionInfo` or nothing | The conversion `read` / `values` apply, fully resolved. |

### Attachments

Files embedded in (or referenced by) the MDF file — `##AT` blocks, e.g. a bus
database or a configuration file.

| Contract | Returns | |
|---|---|---|
| `attachments` | list of `AttachmentInfo` | Every attachment, in file order. Never reads attachment data. |
| `attachment_data(index)` | bytes | The data of the attachment at that position in `attachments`: decompressed when stored compressed, and checked against its MD5 checksum when it has one (a mismatch is an error). Fails with an error (Rust: `MdfError::InvalidArgument`) for an index out of range and for an attachment that only references an external file. On `MdfIndex` this reads the attachment's bytes from the source. `Vec<u8>` in Rust, `bytes` in Python, `Uint8Array` in TypeScript (`async` on `MdfIndex`). |

A channel that references attachments (`cn_at_reference`, as asammdf writes
for a channel's database) is read like any other channel.

`options` is a `ReadOptions`:

| Field | |
|---|---|
| `group` | Look only in the group(s) with this name. A column-oriented file has one group per signal, all named after the source group — every group with the name is searched, then the time groups they use (a time axis shared by several source groups carries only one of their names, but its time channel is found under each). **Or** a position in `groups` (an integer, 0-based): look only in that group, then in the time group it uses. Several groups can share a name (or have none) and repeat channel names — the second `Speed` of two groups named `CAN` is reachable only by position. A position past the last group finds nothing (*channel not found*, its group reported as `#<position>`). A position that is not a non-negative integer is refused: Python raises `TypeError` (not an integer) or `ValueError` (negative or too large), TypeScript an `Error` naming the accepted range 0 to 2³²−1. |
| `start_time`, `end_time` | Inclusive time window in the master channel's unit (seconds relative to the measurement start). Either bound may be omitted. |
| `start_record`, `record_count` | Record window `[start_record, start_record + record_count)`. Reaching past the last record is an error. |
| `raw` | `true`: return the values as stored in the file, without the channel's conversion (default `false`). A linear channel gives its stored numbers, a value-to-text channel its integer keys instead of the texts. Only the requested channel is affected: `timestamps` and time windows still use the physical (converted) time axis. On `MdfIndex` a raw read never fetches the channel's conversion block. Invalidation bits still apply. `unit` is the channel's (physical) unit, unchanged. |

Pass a time window **or** a record window, not both. On `MdfIndex` a window
fetches only the selected records; a time window is located by searching the
master channel with a handful of single-record reads (over a URL, each round
of the search is fetched in parallel). For variable-length channels (text and
byte arrays) only the part of the signal-data stream the window's records
point into is fetched.

A time window needs a non-decreasing master channel, as MDF requires. `Mdf`
and `MdfIndex` locate it with the same search, so they select the same
records, and both refuse a time axis they find going backwards (e.g. two
recordings whose time restarts at 0) or holding `NaN` with an invalid-argument error rather
than returning an arbitrary part of the data — use a record window there. The
same holds for a file that was cut off: its search looks past the end and
fails, while a record window of the part that is left can be read.

A group whose records take no space in the file (it has only virtual
channels) is read as a whole up to 16,777,216 records, because nothing in the
file confirms the number it claims. Read a longer one in record windows. The
same goes for any group of an index with virtual channels that does not know
the file's size.

How `options` is passed:

```rust
mdf.read("Speed", None)?;                                              // Rust: None = no options
mdf.read("Speed", &ReadOptions::new().group("Engine").records(0, 100))?;
mdf.values("Speed", &ReadOptions::new().group(3usize))?;              // the group at position 3
mdf.time_range("Speed", 3usize)?;
mdf.values("Speed", &ReadOptions::new().raw(true))?;                  // stored values
mdf.read_many(&["Speed", "Gear"], &ReadOptions::new().time(Some(1.0), None))?;
```
```python
mdf.read("Speed", group="Engine", start_record=0, record_count=100)    # Python: keywords
mdf.values("Speed", raw=True)                                          # stored values
mdf.values("Speed", group=3)                                           # the group at position 3
mdf["Speed"], mdf["Speed", "Engine"], mdf["Speed", 3]                  # shorthand for read
mdf.read_many(["Speed", "Gear"], start_time=1.0)
```
```ts
mdf.read("Speed", { group: "Engine", startRecord: 0, recordCount: 100 });  // TypeScript: object
mdf.values("Speed", { raw: true });                                         // stored values
mdf.values("Speed", { group: 3 });                                          // the group at position 3
mdf.readMany(["Speed", "Gear"], { startTime: 1.0 });
```

### `MdfIndex` only

| Contract | |
|---|---|
| `to_json()` / `save(path)` | Serialise the index (`save` is Node-only in TypeScript). |
| `validate()` | Check a loaded index for internal consistency. |
| `file_size` | Size in bytes of the indexed file. |
| `source` / `set_source(source)` | The file path or URL reads fetch from. Not serialised — re-attach it after `load` / `from_json`. A source whose size differs from `file_size` (the file was replaced, or is the wrong one) is refused with an invalid-argument error naming both sizes. Only the size is compared: a different file of the same size is not noticed. |
| `byte_ranges(name, group?)` | `(offset, length)` spans holding a channel's samples, for issuing range requests yourself. Refused for variable-length channels. |
| `byte_ranges_for_records(name, start_record, record_count, group?)` | The same for a record window. |

The source is a string in Rust and Python (`http(s)://` URLs, in any letter
case, use range requests; another scheme such as `s3://` is refused — use a
presigned `https://` URL; anything else is a file path). In TypeScript it is a `RangeSource`
object (`FetchRangeSource`, `FileRangeSource`, `BytesRangeSource`, or your own).

Over HTTP a request that fails transiently — a connection error, a stalled
response, or status `408`, `429`, `500`, `502`, `503` or `504` (e.g. S3
`503 SlowDown`) — is retried up to 3 times with exponential backoff (honouring
a `Retry-After` of up to 10 s); other statuses fail at once. Rust and Python
give up on a connection after 30 s and on a response that sends nothing for
60 s. In TypeScript, `FetchRangeSource` takes `retries`, `retryDelayMs` and
`timeoutMs` options (also accepted by `MdfIndex.fromUrl`); the timeout
(default 60 s) applies whenever the server sends nothing — no headers, or no
next part of the body. TypeScript `Mdf.fromUrl` is a single plain `fetch`
without retries.

`MdfIndex` needs a server that answers range requests and tells the size of
the file. Otherwise it fails and says so; `Mdf.from_url` then still works, as
it downloads the whole file. Credentials, query and fragment of a URL are left
out of the messages of failed requests, and a redirect is followed anew for each request.

### `Mdf` only

| Contract | |
|---|---|
| `file_layout()` | A `FileLayout` describing every block in the file. Rust and Python. |

## Types

All of these are plain data with identical fields in every language.

**`Signal`** — what `read` returns.

| Field | |
|---|---|
| `name` | Channel name. |
| `unit` | Physical unit, if any: the channel's own, else the one its conversion states. It belongs to the converted values, so it does not describe `raw` ones. |
| `timestamps` | Master-channel values as `float64`. Empty when the group has no master, or when the channel *is* the master (its `values` are the time axis). |
| `values` | One value per record, conversions applied; an invalid sample is `None` / `NaN` / `null`. |

`values` holds numbers, text or bytes: `Vec<Option<DecodedValue>>` in Rust, a
`ChannelValue[]` in TypeScript, and in Python a `float64` array for numeric
channels or an `object` array of `str` / `bytes` / `None` otherwise. Python
adds `Signal.to_series()` (a `pandas.Series` with a `DatetimeIndex` when the
file records a start time); Rust adds `Signal::values_f64()`.

**Array channels.** A channel stored as an MDF array (`##CA`, CN-template
storage, fixed size) is read as one scalar channel per element, named like
asammdf's `to_dataframe()` columns: `Vec[0]`, `Vec[1]`, … and `Mat[i][j]`
for more dimensions (row-major order). Each element is an ordinary channel —
same unit, comment and conversion as the array, its own invalidation bit — so
every method above works on it; the array's own name is not a channel. Arrays
the mapping does not describe (CG / DG template storage, dynamic sizes,
nested compositions) keep reading as a single channel.

**`GroupInfo`** — `name`, `comment`, `record_count`, `channel_names`,
`master_channel` (name of the time channel, local or the remote master of a
column-oriented group), `channels` (list of `ChannelInfo`), `source` (the
group's acquisition source, a `SourceInfo`, or nothing).

**`ChannelInfo`** — `name`, `unit`, `comment`, `data_type`, `bit_count`,
`is_master`, `is_vlsd`, `has_conversion`, `source` (the channel's signal
source, a `SourceInfo`, or nothing).

**`SourceInfo`** — a `##SI` source block: the ECU, bus, device, tool or user
a channel or group comes from. `name` (e.g. the ECU name) and `path`
(tool-specific path, e.g. the bus or ECU namespace) identify it; `comment`
(text, or the raw XML of a `##MD` comment), `source_type` (`OTHER`, `ECU`,
`BUS`, `IO`, `TOOL`, `USER`), `bus_type` (`NONE`, `OTHER`, `CAN`, `LIN`,
`MOST`, `FLEXRAY`, `K_LINE`, `ETHERNET`, `USB`; either is `UNKNOWN` for a
value the specification does not define) and `simulated` describe it. A
source block that cannot be read is reported as no source. `MdfIndex` records
every source when it is built — each distinct source once in the index, so a
saved index answers without the file, and a URL build fetches the few source
blocks along with the rest of the metadata. Indexes saved by older versions
report no sources until rebuilt.

`data_type` is a string, the same in every language: `FloatLE`, `FloatBE`, `UnsignedIntegerLE`,
`UnsignedIntegerBE`, `SignedIntegerLE`, `SignedIntegerBE`, `StringUtf8`,
`StringLatin1`, `StringUtf16LE`, `StringUtf16BE`, `ByteArray` (plus, when
reading, `MimeSample`, `MimeStream`, `CanOpenDate`, `CanOpenTime`, `ComplexLE`,
`ComplexBE`, `Unknown`). The last five are recognised but not decoded: their
samples read as nothing, like invalid ones. `MdfWriter.add_channel` takes the same names (the
writable subset is listed under [Writing](#writing-mdfwriter)). In Rust
`ChannelInfo.data_type` is this string and the writer takes the `DataType`
enum whose variants carry the same names.

**`ConversionInfo`** — `type` (`Identity`, `Linear`, `Rational`, `Algebraic`,
`TableLookupInterp`, `TableLookupNoInterp`, `RangeLookup`, `ValueToText`,
`RangeToText`, `TextToValue`, `TextToText`, `BitfieldText`), `values` (the
block's numeric parameters — `[offset, factor]` for `Linear`), `precision`,
`flags`, and when present `physical_range` (`[min, max]`, only when `flags`
bit 1 marks it valid), `formula`, `texts`
and `refs` (keyed by reference index; for `ValueToText`, `values[i]` maps to
`texts[i]` and index `len(values)` is the default) and `default`. A struct in
Rust (field `conversion_type`), a `dict` in Python, an object in TypeScript
(whose `texts` / `refs` keys are strings, as all JS object keys are).

**`TimeRange`** — `start`, `end`. A struct in Rust, a `(start, end)` tuple in
Python, an object in TypeScript.

**`AttachmentInfo`** — `file_name`, `mime_type`, `comment` (each text or
nothing; a `##MD` comment is its raw XML), `embedded` (the data is stored in
the file; otherwise `file_name` names an external file), `compressed` (stored
zlib-compressed), `original_size` (bytes of the original data),
`embedded_size` (bytes stored in the file, 0 for an external attachment) and
`md5` (lowercase hex MD5 of the original data, or nothing).

## Writing: `MdfWriter`

Rust and Python write to a file: `MdfWriter::new(path)` / `MdfWriter(path)`,
and `finalize()` closes it. TypeScript runs in wasm without a filesystem:
`new MdfWriter()` writes to memory and `finalize()` returns the file as a
`Uint8Array`. Everything in between is identical.

| Step | Contract | |
|---|---|---|
| 1 | `init_mdf_file()` | Write the file header. Stamps the current time (not in TypeScript). |
| | `set_start_time(ns)` | Set the measurement start, nanoseconds since the Unix epoch. |
| 2 | `add_channel_group(name?)` → id | |
| | `set_channel_group_comment(group, comment)` | |
| 3 | `add_time_channel(group, name)` → id | 64-bit float master channel. Add it first. |
| | `add_float_channel` / `add_float32_channel` | 64 / 32-bit float. |
| | `add_int_channel` / `add_sint_channel` | 64-bit **unsigned** / **signed** integer. |
| | `add_string_channel` | Variable-length UTF-8 text. |
| | `add_channel(group, name, data_type)` | A channel by data-type name: `FloatLE`, `UnsignedIntegerLE`, `SignedIntegerLE` (each **32 bits** wide), a text type or `ByteArray` (variable-length channels; text in the type's own encoding). Other types, including the big-endian ones, can be read but not written and are refused. |
| | `set_time_channel(channel)` | Mark an existing channel as the master. A group has one time channel: the previous one becomes an ordinary channel. A text or byte channel is refused. |
| | `add_linear_conversion(channel, offset, factor)` | `physical = offset + factor * raw`. |
| | `add_value_to_text_conversion(channel, mapping, default_text)` | `mapping` is a list of `(raw integer, text)` pairs. |
| | `add_attachment(file_name, data, mime_type?, comment?, compress?)` → index | Embed a file (with its MD5 checksum; zlib-compressed when `compress`, default `false`). Any time after `init_mdf_file` while no data block is open. Returns its index in `attachments`. Rust takes every argument explicitly (`mime_type` / `comment` as `Option<&str>`, `compress` as `bool`); TypeScript takes `{ mimeType, comment, compress }` as a third argument. |
| 4 | `start_data_block(group)` | After all channels and conversions of the group. Several groups may be open and written in turn; write batches then, because each switch starts a new block in the file. A group that already has records cannot be started again. |
| | `write_record(group, values)` | One value per channel, in the order the channels were added. |
| | `write_columns(group, columns)` | Many records at once: one typed array per channel. The fast path. |
| | `finish_data_block(group)` | |
| 5 | `finalize()` | Also finishes the groups that are still open. |

Record values are plain values in Python and TypeScript (`float` / `int` /
`str` / `bytes`; `number` / `bigint` / `string` / `Uint8Array`) and
`DecodedValue`s in Rust. Python and TypeScript accept and refuse exactly the
same values (the rules live once, in the Rust core):

- float channels take any number;
- integer channels take integers, and numbers with an integral value — never
  a fraction, `NaN`, a negative into an unsigned channel, or a value that does
  not fit the channel's width;
- text channels take text only, `ByteArray` channels bytes only;
- booleans are refused.

MDF text ends at a NUL character, so text that contains one reads back cut off
there (`ByteArray` channels keep every byte).

A refused value is an error, and the record it belongs to is not written at
all — the writer stays usable. Integers are never silently truncated, on any
write path (`write_record` and `write_columns` alike); a float written to a
32-bit float channel is rounded to `float32` as usual. Columns are `numpy` arrays (`float64`, `float32`,
`uint64`, `int64`), typed arrays (`Float64Array`, `Float32Array`,
`BigUint64Array`, `BigInt64Array`) or `ColumnData` slices.

```python
w = mf4_rs.MdfWriter("out.mf4")
w.init_mdf_file()
g = w.add_channel_group("Engine")
w.add_time_channel(g, "Time")
speed = w.add_float_channel(g, "Speed")
w.add_linear_conversion(speed, 0.0, 3.6)            # m/s -> km/h
w.start_data_block(g)
w.write_record(g, [0.0, 12.5])
w.write_columns(g, [numpy.arange(1.0, 4.0), numpy.ones(3)])
w.finish_data_block(g)
w.finalize()
```

## File tools

| Contract | Rust | Python | TypeScript | |
|---|---|---|---|---|
| `to_column_oriented(input, output, options)` → `ColumnReport` | ✓ | ✓ | ✓ | Rewrite a file as column-oriented MDF 4.20 — one group per signal, metadata at the front, each signal's samples contiguous — so a remote `MdfIndex` reads one signal with one or two range requests. Streaming, bounded memory. |
| `cut_mdf_by_time(input, output, start, end)` | ✓ | ✓ | | Keep the records whose master (time) value lies in `[start, end]`, copied as they are stored; a group without a master is kept whole. Attachments are kept whole. A virtual channel becomes a stored one with the same values. Bounds match with a relative tolerance of 1e-12, so a time accumulated to 0.30000000000000004 lies within a bound of 0.3. |
| `cut_mdf_by_utc(input, output, start, end)` | ✓ | ✓ | | The same with absolute UTC bounds (nanoseconds in Rust; `datetime`, ISO string or seconds in Python). A start time that the file marks as local time is taken as UTC. A group whose master is an angle, a distance or an index is kept whole. |
| `merge_files(output, first, second)` | ✓ | ✓ | | Merge two recordings into one with a single time axis. The output starts when the earlier recording did, and **the times of the later one are shifted by the difference**; see below. Groups with the same name (or both without one) and the same layout, units and conversions are joined; all others stay separate. Records and channel properties are copied as they are stored. Both files' attachments are kept, an identical one once. |
| `FileLayout` | ✓ | ✓ | | Block-level layout inspector (`from_file`, `to_text`, `to_tree`, `to_json`). |

`to_column_oriented` options are `block_size`, `memory_budget`,
`read_chunk_size` and `share_identical_time` (merge byte-identical time
axes); the report has
`source_groups`, `time_groups`, `signal_groups`, `shared_time_groups`,
`data_blocks`, `metadata_size`, `file_size` and `skipped_channels`. TypeScript
takes and returns bytes (`toColumnOriented(bytes, options)` →
`{ bytes, report }`), with `toColumnOrientedFile` (Node) and
`toColumnOrientedStream` for files too large to hold in memory.

**Times in a merge.** The earlier file comes first whatever the order of the
arguments, and the output has its start time, comment and history. Shifted times
keep their data type and conversion when that holds them exactly; otherwise they
are stored as `float64` seconds. A group's first time axis is shifted; a second
one would not be. Angle, distance and index axes are never shifted. When a file states no start time, or both state the same one,
there is nothing to shift by: the times are kept and the order is that of the
arguments. A start time marked as local time is compared as if it were UTC.
Joined records are not sorted: when the recordings overlap, the times go back
where the second one begins, and a time window on such a group is refused.

All three keep the file's comment, start time and history. They refuse a file
with a channel whose conversion no reader can use or that refers to something
missing, as the output would otherwise hold raw values that look like physical
ones. (A formula or conversion type that only this library does not know is
copied, and reading it fails in the output as in the source. Only a merge that
has to shift times stored that way refuses them.)
Cut and merge refuse column-oriented files and unsorted ones. Merging a third
file into the result of a merge keeps a group apart when the first merge had to
store its times differently, or its virtual channels. Where
a maximum-length channel's valid length is held by another channel, reads
return the whole field; cut and merge keep the link to that channel, a column
does not. Members of a structure channel (a `##CN` list as composition) are not
read or copied, only the structure itself is.

The path-based tools write a temporary file next to the output and rename it
when it is complete, so the output may be one of the inputs, and a failed call
leaves an existing output file as it was. Windows does not replace a file that
is mapped into memory: there, close every `Mdf` of the output first.

The cut, merge and layout tools are path-based and not part of the TypeScript
package.

## Language extensions

Each language may add what only it can offer. These are listed under `extra`
in `api-contract.json`, so they are deliberate rather than drift.

**Rust**

- Block access underneath the contract: `Mdf::channel_groups()` → `ChannelGroup` → `Channel` (`decoded_values()`, `values()`, `conversion()`, `block()`), `Mdf::find_channel`, the public `MdfIndex.channel_groups` field, `MdfIndex::indexed_channel` and `conversion_block`.
- Custom byte sources: implement `ByteRangeReader`, build with `MdfIndex::from_range_reader` (which tells the reader the file's size through `size_hint`), read through `index.open(reader)` → `MdfReader`, which has the same `read` / `read_many` / `values` / `time_range` methods.
- Low-level writer building blocks: `add_channel_with`, `add_channel_group_with`, `start_data_block_with`, `write_records*`, `write_raw_record`, `write_block`, …

**Python**

- `obj[name]` and `obj[name, group]` — shorthand for `read`.
- `Signal.to_series()` — pandas integration.

**TypeScript**

- `dispose()` on every class (wasm memory is not garbage-collected); `using` is supported.
- `ReadOptions.source` — read one call from a different `RangeSource`.
- `MdfIndex.fromRangeSource(source)` plus the fragment API (`signalByteRanges`, `valuesFromFragments`, `readFromFragments`) for callers that fetch bytes themselves.
- `mf4-rs/web` — the browser entry point; `await init()` once before use.

## Keeping it in sync

Two things are checked, by one test file per language:

- **Names.** [`api-contract.json`](api-contract.json) lists every class,
  method, accessor, type field, function and export; each test compares it
  with what its binding really exposes.
- **Behaviour.** Each language builds the same file with its own `MdfWriter`,
  answers the calls listed in
  [`tests/contract/scenario.json`](../tests/contract/scenario.json) with both
  `Mdf` and `MdfIndex` — whole and windowed reads, groups without a master,
  empty groups, text encodings, error cases — and must reproduce
  [`tests/contract/golden.json`](../tests/contract/golden.json) exactly. The
  same file lists which values `write_record` must accept and refuse.

| Language | Test | Run |
|---|---|---|
| Rust | `tests/api_contract.rs` | `cargo test --test api_contract` |
| Python | `tests/test_api_contract.py` | `python tests/test_api_contract.py` |
| TypeScript | `js/test/contract.test.ts` | `cd js && npm test` |

To change the API:

1. Edit `api-contract.json` and this page.
2. Implement the change in Rust (`src/api/mdf.rs`, `src/index/`, `src/writer/mdf_writer/simple.rs`, `src/types.rs`).
3. Mirror it in `src/python.rs` (then regenerate the stubs: `cargo run --features stubs --bin stub_gen`) and in `src/wasm.rs` + `js/src/`.
4. Run the three tests. A name that exists in only one language must be listed under that language's `extra`, or the tests fail.
5. If answers change on purpose, regenerate the golden file with `UPDATE_GOLDEN=1 cargo test --test api_contract` — the Python and TypeScript tests must then match it without further changes. New behaviour deserves a new case in `scenario.json`.

The `.github/workflows/tests.yml` workflow runs all three on every pull request.
