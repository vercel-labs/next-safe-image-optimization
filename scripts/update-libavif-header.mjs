// Copies libavif's header and license, at a pinned commit, into crates/libavif-sys: its build script
// generates bindings from include/avif/avif.h (with bindgen), and LICENSE is the header's license.
// Both files are committed, so this is only needed to change the pinned commit:
//
//   pnpm update:libavif-header

import { execFileSync } from 'node:child_process'
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

const LIBAVIF_REPOSITORY = 'https://github.com/AOMediaCodec/libavif'
// v1.0.0, the oldest release with soname 16. libavif only appends struct fields and functions within
// a soname, so bindings from the oldest release are correct for all of them, and a field or function
// added later is a compile error instead of a crash with an older library.
const LIBAVIF_COMMIT = 'bc41fc5b22786976ca23664905875ccd104f55c4'

const root = join(import.meta.dirname, '..')
const crate = join(root, 'crates', 'libavif-sys')

const checkout = mkdtempSync(join(tmpdir(), 'nsio-libavif-'))
try {
  const git = (...args) => execFileSync('git', args, { cwd: checkout, stdio: 'inherit' })
  git('init', '--quiet')
  // Only the commit and the two files, not the whole history (or the test images).
  git('fetch', '--quiet', '--depth=1', '--filter=blob:none', LIBAVIF_REPOSITORY, LIBAVIF_COMMIT)
  git('checkout', '--quiet', 'FETCH_HEAD', '--', 'include/avif/avif.h', 'LICENSE')

  // The rest of libavif's LICENSE is for files that aren't in the header.
  const license = readFileSync(join(checkout, 'LICENSE'), 'utf8')
    .split(/^-{10,}$/m)[0]
    .trim()
  const preamble = [
    "nsio-libavif-sys includes libavif's header (include/avif/avif.h), and its",
    'bindings are generated from it, so they have the same license as the header,',
    "below. It's the first section of libavif's LICENSE file: the rest of that file",
    'covers other parts of libavif, which this crate has nothing from.',
  ].join('\n')
  writeFileSync(join(crate, 'LICENSE'), `${preamble}\n\n${'-'.repeat(80)}\n\n${license}\n`)

  mkdirSync(join(crate, 'include', 'avif'), { recursive: true })
  copyFileSync(
    join(checkout, 'include', 'avif', 'avif.h'),
    join(crate, 'include', 'avif', 'avif.h'),
  )
} finally {
  rmSync(checkout, { recursive: true, force: true })
}
