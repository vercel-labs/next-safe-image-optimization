#!/usr/bin/env node
// Builds the wasm module (`crates/wasm`) for `wasm32-wasip1`, and checks its imports against an
// allowlist. The JS package uses it with `NEXT_SAFE_IMAGE_OPTIMIZATION_WASM_PATH`.
//
// The module is `target/wasm32-wasip1/debug/nsio_wasm.wasm`, where cargo builds it, or for release
// builds, `target/wasm32-wasip1/release/nsio_wasm.opt.wasm`: cargo's output, optimized by binaryen's
// wasm-opt. It's a separate file because cargo hard-links its output to a copy in `deps/`, and only
// replaces it when it rebuilds.
//
// wasi-sdk is only needed to compile libwebp and mozjpeg (C). Rust links with its own wasi-libc.
//
// Usage: WASI_SDK_PATH=/path/to/wasi-sdk [BINARYEN_PATH=/path/to/binaryen] \
//   node scripts/build-wasm.mjs [cargo build arguments]

import { spawnSync } from 'node:child_process'
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, relative } from 'node:path'

const root = join(import.meta.dirname, '..')
const target = 'wasm32-wasip1'
const args = process.argv.slice(2)

/** The output directory of the profile that `args` chooses (`--release`, `-r`, or `--profile`). */
function profileDir() {
  let profile = 'dev'
  for (let i = 0; i < args.length; i++) {
    if (args[i] === '--release' || args[i] === '-r') {
      profile = 'release'
    } else if (args[i] === '--profile') {
      profile = args[++i]
    } else if (args[i].startsWith('--profile=')) {
      profile = args[i].slice('--profile='.length)
    }
  }
  return profile === 'dev' ? 'debug' : profile
}

const exe = process.platform === 'win32' ? '.exe' : ''
const profile = profileDir()

const wasiSdk = process.env.WASI_SDK_PATH
if (!wasiSdk || !existsSync(join(wasiSdk, 'bin', 'clang'))) {
  console.error(
    'Set WASI_SDK_PATH to a wasi-sdk installation (https://github.com/WebAssembly/wasi-sdk).',
  )
  process.exit(1)
}

// Checked before building, so that a missing binaryen doesn't fail after a long release build.
const binaryen = process.env.BINARYEN_PATH
const wasmOpt = binaryen && join(binaryen, 'bin', `wasm-opt${exe}`)
if (profile === 'release' && !(wasmOpt && existsSync(wasmOpt))) {
  console.error(
    'Set BINARYEN_PATH to a binaryen release (https://github.com/WebAssembly/binaryen/releases), ' +
      'with wasm-opt in its bin directory. CI pins the version in build_and_test.yml.',
  )
  process.exit(1)
}
// The release profile's `strip = "symbols"` would remove the module's `target_features` section,
// which wasm-opt reads the features it may use from. wasm-opt strips the rest afterwards. This only
// overrides nsio-wasm's own setting: changing the whole profile would also change the build
// scripts' fingerprints, which share `target/release` with the native release build.
const cargoArgs = ['build', '--package=nsio-wasm', '--locked', `--target=${target}`]
if (profile === 'release') {
  cargoArgs.push('--config', 'profile.release.package.nsio-wasm.strip="debuginfo"')
}
const cargo = spawnSync('cargo', [...cargoArgs, ...args], {
  cwd: root,
  stdio: 'inherit',
  env: {
    ...process.env,
    CC_wasm32_wasip1: join(wasiSdk, 'bin', `clang${exe}`),
    AR_wasm32_wasip1: join(wasiSdk, 'bin', `llvm-ar${exe}`),
  },
})
if (cargo.status !== 0) {
  process.exit(cargo.status ?? 1)
}

/**
 * Returns `module` without `feature` in its `target_features` custom section.
 *
 * TODO: Delete this when Node.js 20 support is dropped. LLVM's default CPU enables extended-const,
 * which Node.js 20 (V8 11.3) doesn't support. Rust's prebuilt std and wasi-libc, and the C
 * libraries from wasi-sdk's clang, all claim it, so wasm-ld lists it in the section even though
 * nothing uses it, and wasm-opt would be free to use it. wasm-opt's `--disable-*` flags don't
 * override the section, and wasm-ld's `--features` rejects inputs that claim more.
 */
function withoutTargetFeature(module, feature) {
  let pos = 8 // Magic number and version.
  const readU32 = () => {
    let result = 0
    for (let shift = 0; ; shift += 7) {
      const byte = module[pos++]
      result |= (byte & 0x7f) << shift
      if (!(byte & 0x80)) {
        return result >>> 0
      }
    }
  }
  const encodeU32 = (value) => {
    const bytes = []
    do {
      let byte = value & 0x7f
      value >>>= 7
      if (value) byte |= 0x80
      bytes.push(byte)
    } while (value)
    return Buffer.from(bytes)
  }
  const readName = () => {
    const length = readU32()
    pos += length
    return module.toString('utf8', pos - length, pos)
  }
  while (pos < module.length) {
    const start = pos
    const id = module[pos++]
    const size = readU32()
    const end = pos + size
    if (id === 0 && readName() === 'target_features') {
      // Each entry is a prefix byte (`+` used, `-` disallowed, `=` required) and a name.
      const entries = []
      for (let count = readU32(); count > 0; count--) {
        const entryStart = pos++
        if (readName() !== feature) {
          entries.push(module.subarray(entryStart, pos))
        }
      }
      const name = Buffer.from('target_features')
      const body = Buffer.concat([
        encodeU32(name.length),
        name,
        encodeU32(entries.length),
        ...entries,
      ])
      return Buffer.concat([
        module.subarray(0, start),
        Buffer.from([0]),
        encodeU32(body.length),
        body,
        module.subarray(end),
      ])
    }
    pos = end
  }
  throw new Error('The wasm module has no target_features section')
}

const cargoOutput = join(root, 'target', target, profile, 'nsio_wasm.wasm')
let file = cargoOutput
if (profile === 'release') {
  file = join(root, 'target', target, profile, 'nsio_wasm.opt.wasm')
  const tempDir = mkdtempSync(join(tmpdir(), 'nsio-wasm-'))
  let opt
  try {
    const input = join(tempDir, 'nsio_wasm.wasm')
    writeFileSync(input, withoutTargetFeature(readFileSync(cargoOutput), 'extended-const'))
    // wasm-opt only uses the features in the module's `target_features` section, then strips the
    // custom sections that are left: names, producers, and the features themselves.
    opt = spawnSync(
      wasmOpt,
      ['-O3', '--strip-debug', '--strip-producers', '--strip-target-features', input, '-o', file],
      { stdio: 'inherit' },
    )
  } finally {
    rmSync(tempDir, { recursive: true, force: true })
  }
  if (opt.status !== 0) {
    process.exit(opt.status ?? 1)
  }
}

// What the module may import, by import module. These are exactly what
// `packages/nsio/wasm-worker.ts` provides: the WASI filesystem functions always fail (there are no
// preopened directories), and the only call into JS is `nsio.decoded`, which takes no arguments.
const allowedImports = new Map([
  ['env', new Set(['memory'])],
  ['nsio', new Set(['decoded'])],
  [
    'wasi_snapshot_preview1',
    new Set([
      'clock_time_get',
      'environ_get',
      'environ_sizes_get',
      'fd_close',
      'fd_fdstat_get',
      'fd_filestat_get',
      'fd_prestat_dir_name',
      'fd_prestat_get',
      'fd_read',
      'fd_seek',
      'fd_write',
      'path_filestat_get',
      'path_open',
      'proc_exit',
      'random_get',
      'sched_yield',
    ]),
  ],
])
const wasm = await WebAssembly.compile(readFileSync(file))
const disallowed = WebAssembly.Module.imports(wasm)
  .filter(({ module, name }) => !allowedImports.get(module)?.has(name))
  .map(({ module, name }) => `${module}.${name}`)
if (disallowed.length > 0) {
  console.error(`The wasm module has imports that aren't allowed: ${disallowed.join(', ')}`)
  process.exit(1)
}
console.log(`Checked the imports of ${relative(root, file)}`)
