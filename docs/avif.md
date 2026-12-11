# AVIF output

AVIF output requires a system installation of `libavif` 1.x (soname 16) built with `libaom`. If it cannot be loaded, encoding AVIF rejects with `ERR_UNSUPPORTED_OUTPUT_FORMAT`.

AVIF input does not need `libavif`; it always uses the bundled Rust decoder.

## Installing libavif

| Platform            | Install                           | Library                                                               |
| ------------------- | --------------------------------- | --------------------------------------------------------------------- |
| Debian / Ubuntu     | `apt install libavif16`           | `libavif.so.16`                                                       |
| Other Linux (glibc) | Distro's `libavif` 1.x package    | `libavif.so.16`                                                       |
| macOS               | `brew install libavif`            | `libavif.16.dylib` (also checks `/opt/homebrew/lib` on Apple Silicon) |
| Windows             | `vcpkg install libavif[aom]`      | `avif.dll`                                                            |
| Linux (musl)        | Not supported (statically linked) | —                                                                     |
| WebAssembly         | Not supported                     | —                                                                     |

On Windows, the `[aom]` vcpkg feature is required, and vcpkg's `bin` directory isn't on the default DLL search path. Set `NEXT_SAFE_IMAGE_OPTIMIZATION_LIBAVIF_PATH` to `<vcpkg root>\installed\<triplet>\bin\avif.dll`.

## Checking availability

`pool.capabilities()` reports whether AVIF output is available and, if not, why:

```js
const { avif } = (await defaultPool().capabilities()).outputFormats
// { supported: true, library: { file: 'libavif.so.16', version: '1.2.1', codecs: 'dav1d [dec]:1.5.1, aom [enc/dec]:3.12.1, ...' } }
// { supported: false, reason: 'NOT_FOUND', message: "couldn't load libavif: libavif.so.16 (...)" }
```

When it's unsupported, `message` explains the failure (such as each path the loader tried), and `reason` is one of:

- **`'DISABLED'`**: The pool was created with `disableLibAvif: true`, or `NEXT_SAFE_IMAGE_OPTIMIZATION_DISABLE_LIBAVIF=1` is set.
- **`'UNSUPPORTED_PLATFORM'`**: The backend can't load `libavif` (WebAssembly, or the statically linked musl worker).
- **`'NOT_FOUND'`**: `libavif` or one of its dependencies (such as `libaom`) couldn't be loaded.
- **`'MISSING_SYMBOL'`** or **`'UNSUPPORTED_VERSION'`**: The loaded library isn't a compatible `libavif` 1.x build.
- **`'NO_AOM_ENCODER'`**: `libavif` wasn't built with `libaom`, the only AV1 encoder that works in the worker sandbox.

## Configuration

By default, workers use the platform's default library search path. Workers run with a cleared environment (`LD_LIBRARY_PATH`, `DYLD_LIBRARY_PATH`, and `PATH` are not inherited). A `Pool` reads the following settings when it is created:

- `NEXT_SAFE_IMAGE_OPTIMIZATION_LIBAVIF_PATH`: Load `libavif` only from this path (relative paths are resolved against the current working directory). On Windows, dependencies like `aom.dll` are also looked up in the same directory.
- `NEXT_SAFE_IMAGE_OPTIMIZATION_DISABLE_LIBAVIF=1`: Disable `libavif` loading (equivalent to the `disableLibAvif: true` pool option).
- `NEXT_SAFE_IMAGE_OPTIMIZATION_DISABLE_LIBAVIF_HOMEBREW=1`: On macOS, don't fall back to `/opt/homebrew/lib`.

## Threads

`libaom` can encode a single image on several threads, up to the `maxThreadsPerImage` pool option (by default, `min(4, os.availableParallelism())`, where workers can use more than one thread). On a 4-megapixel image at the default effort, 2 threads are about 1.7x as fast as one, 4 about 2.4x, and 8 about 2.9x. Extra threads don't help throughput when every worker is busy.

On Linux, that needs the fork server and Linux 5.5 or later, which enforces the limit (see [Threads](safety.md#threads)). Otherwise, workers use one thread. `pool.capabilities()` reports how many threads workers use, and why not more (its `sandbox`).

Output with more than one thread can differ slightly from single-threaded output, but it's the same for any number of threads above one.
