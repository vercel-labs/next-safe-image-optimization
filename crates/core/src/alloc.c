// The C libraries' allocator, and the shared allocation counter and limit used by Rust's
// `ExitOnOom` (`crates/core/src/alloc.rs`).
//
// `.cargo/config.toml` compiles libwebp and mozjpeg with `-Dmalloc=nsio_c_malloc` (and the same
// for `calloc`, `realloc`, and `free`), so their allocations count towards the same limit as
// Rust's. `crates/core/build.rs` links this file as `static:+whole-archive` so `nsio_c_malloc` and
// friends are always in the link before `libwebp-sys` and `mozjpeg-sys` are scanned.
//
// Each C allocation counts its usable size, which `free` can look up again, so there's no header.
// A pointer allocated on one side of the redirect and freed on the other only makes the count
// drift. Like `ExitOnOom`, these exit instead of returning null.

// Undo `.cargo/config.toml`'s `CFLAGS` so this file calls the real libc allocator.
#undef malloc
#undef calloc
#undef realloc
#undef free

#include <stdatomic.h>
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>

#if defined(_WIN32)
#include <malloc.h>
#else
#include <unistd.h>
#if defined(__APPLE__)
#include <malloc/malloc.h>
#elif defined(__linux__) || defined(__wasi__)
#include <malloc.h>
#else
#error "unsupported target: no malloc usable-size function"
#endif
#endif

// Must match `EXIT_OUT_OF_MEMORY` and `EXIT_MEMORY_LIMIT` in `crates/core/src/protocol.rs`.
#define NSIO_EXIT_OUT_OF_MEMORY 86
#define NSIO_EXIT_MEMORY_LIMIT 90

static atomic_size_t ALLOCATED = 0;
static atomic_size_t LIMIT = SIZE_MAX;

static size_t saturating_add(size_t a, size_t b) {
    return a > SIZE_MAX - b ? SIZE_MAX : a + b;
}

static size_t saturating_sub(size_t a, size_t b) {
    return a > b ? a - b : 0;
}

static size_t saturating_mul(size_t a, size_t b) {
    if (b != 0 && a > SIZE_MAX / b) {
        return SIZE_MAX;
    }
    return a * b;
}

static size_t usable_size(void *ptr) {
#if defined(__linux__) || defined(__wasi__)
    return malloc_usable_size(ptr);
#elif defined(__APPLE__)
    return malloc_size(ptr);
#elif defined(_WIN32)
    return _msize(ptr);
#endif
}

void nsio_alloc_set_limit(size_t bytes) {
    atomic_store_explicit(&LIMIT, bytes, memory_order_relaxed);
}

size_t nsio_alloc_allocated_bytes(void) {
    return atomic_load_explicit(&ALLOCATED, memory_order_relaxed);
}

void nsio_alloc_grow(size_t bytes) {
    size_t prev = atomic_fetch_add_explicit(&ALLOCATED, bytes, memory_order_relaxed);
    size_t allocated = saturating_add(prev, bytes);
    if (allocated > atomic_load_explicit(&LIMIT, memory_order_relaxed)) {
        _exit(NSIO_EXIT_MEMORY_LIMIT);
    }
}

// Saturates instead of wrapping. The count is shared with the C allocator, and if C frees a
// pointer that it didn't count, the count goes lower than Rust's live allocations, so Rust's later
// deallocations could take it below zero. A wrapped count would make every later allocation exceed
// the limit.
void nsio_alloc_shrink(size_t bytes) {
    size_t allocated = atomic_load_explicit(&ALLOCATED, memory_order_relaxed);
    while (!atomic_compare_exchange_weak_explicit(
        &ALLOCATED,
        &allocated,
        saturating_sub(allocated, bytes),
        memory_order_relaxed,
        memory_order_relaxed)) {
    }
}

// Exits before allocating `bytes` if that would exceed the limit, so that a huge request fails
// with `EXIT_MEMORY_LIMIT` instead of `EXIT_OUT_OF_MEMORY` (or succeeding without touching memory,
// with overcommit).
static void check_room(size_t bytes) {
    if (saturating_add(atomic_load_explicit(&ALLOCATED, memory_order_relaxed), bytes)
        > atomic_load_explicit(&LIMIT, memory_order_relaxed)) {
        _exit(NSIO_EXIT_MEMORY_LIMIT);
    }
}

static void *counted(void *ptr, size_t requested) {
    if (ptr == NULL) {
        // `malloc(0)` may return null.
        if (requested == 0) {
            return NULL;
        }
        _exit(NSIO_EXIT_OUT_OF_MEMORY);
    }
    nsio_alloc_grow(usable_size(ptr));
    return ptr;
}

void *nsio_c_malloc(size_t size) {
    check_room(size);
    return counted(malloc(size), size);
}

void *nsio_c_calloc(size_t count, size_t size) {
    // On overflow, `requested` saturates, so with a limit set, `check_room` exits with
    // `EXIT_MEMORY_LIMIT`. Without one, `calloc` fails, and `counted` exits with
    // `EXIT_OUT_OF_MEMORY`.
    size_t requested = saturating_mul(count, size);
    check_room(requested);
    return counted(calloc(count, size), requested);
}

void nsio_c_free(void *ptr) {
    if (ptr != NULL) {
        nsio_alloc_shrink(usable_size(ptr));
        free(ptr);
    }
}

void *nsio_c_realloc(void *ptr, size_t size) {
    if (ptr == NULL) {
        return nsio_c_malloc(size);
    }
#if defined(__GLIBC__) || defined(_WIN32)
    // glibc and the Windows CRT free `ptr` and return null. Elsewhere (macOS, musl, wasi-libc),
    // `realloc(ptr, 0)` returns a minimal block, so callers treat null as failure (with `ptr`
    // still allocated), and the general path below matches that.
    if (size == 0) {
        nsio_c_free(ptr);
        return NULL;
    }
#endif
    size_t old = usable_size(ptr);
    check_room(saturating_sub(size, old));
    void *next = realloc(ptr, size);
    if (next == NULL) {
        // `ptr` is still allocated, but nothing will free it.
        _exit(NSIO_EXIT_OUT_OF_MEMORY);
    }
    size_t new_size = usable_size(next);
    if (new_size >= old) {
        nsio_alloc_grow(new_size - old);
    } else {
        nsio_alloc_shrink(old - new_size);
    }
    return next;
}
