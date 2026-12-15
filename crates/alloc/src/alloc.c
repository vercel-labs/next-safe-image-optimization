// The C libraries' allocator, and (when `NSIO_COUNT_ALLOCATIONS` is defined) the shared allocation
// counter and limit used by Rust's `ExitOnOom` (`crates/alloc/src/lib.rs`).
//
// `.cargo/config.toml` compiles every C dependency (libwebp, mozjpeg, and libimagequant) with
// `-Dmalloc=nsio_c_malloc` (and the same for `calloc`, `realloc`, and `free`), on every target.
// `crates/alloc/build.rs` links this file as `static:+whole-archive` so `nsio_c_malloc` and friends
// are always in the link before the C libraries are scanned.
//
// Where `ExitOnOom` counts allocations (`NSIO_COUNT_ALLOCATIONS`: macOS and Windows, or the
// `force-count-allocations` feature), each C allocation counts its usable size, which `free` can
// look up again, so there's no header. A pointer allocated on one side of the redirect and freed on
// the other only makes the count drift. Like `ExitOnOom`, these exit instead of returning null.
//
// Elsewhere (Linux and wasm), the OS or the wasm memory limits the C libraries, so these only call
// `malloc` and friends, and exit on failure (otherwise libjpeg's error handler would panic, and the
// worker would abort).

// Undo `.cargo/config.toml`'s `CFLAGS` so this file calls the real libc allocator.
#undef malloc
#undef calloc
#undef realloc
#undef free

#include <stdatomic.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>

#if !defined(_WIN32)
#include <unistd.h>
#endif

// Must match `EXIT_OUT_OF_MEMORY` in `crates/alloc/src/lib.rs`.
#define NSIO_EXIT_OUT_OF_MEMORY 86

static size_t saturating_mul(size_t a, size_t b) {
    if (b != 0 && a > SIZE_MAX / b) {
        return SIZE_MAX;
    }
    return a * b;
}

#ifdef NSIO_COUNT_ALLOCATIONS

#if defined(_WIN32)
#include <malloc.h>
#elif defined(__APPLE__)
#include <malloc/malloc.h>
#elif defined(__linux__) || defined(__wasi__)
#include <malloc.h>
#else
#error "unsupported target: no malloc usable-size function"
#endif

static atomic_size_t ALLOCATED = 0;
static atomic_size_t LIMIT = SIZE_MAX;

static size_t saturating_add(size_t a, size_t b) {
    return a > SIZE_MAX - b ? SIZE_MAX : a + b;
}

static size_t saturating_sub(size_t a, size_t b) {
    return a > b ? a - b : 0;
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
        _exit(NSIO_EXIT_OUT_OF_MEMORY);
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

// Exits before allocating `bytes` if that would exceed the limit, so that a huge allocation fails
// the same way, instead of succeeding without touching memory (with overcommit).
static void check_room(size_t bytes) {
    if (saturating_add(atomic_load_explicit(&ALLOCATED, memory_order_relaxed), bytes)
        > atomic_load_explicit(&LIMIT, memory_order_relaxed)) {
        _exit(NSIO_EXIT_OUT_OF_MEMORY);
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
    // On overflow, `calloc` fails, which exits.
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

#else

static atomic_bool SHIM_CALLED = false;

bool nsio_c_was_shim_called(void) {
    return atomic_load_explicit(&SHIM_CALLED, memory_order_relaxed);
}

// `malloc(0)` may return null, and so does `realloc(ptr, 0)` on glibc, after freeing `ptr`.
static void *check(void *ptr, size_t requested) {
    if (ptr == NULL && requested != 0) {
        _exit(NSIO_EXIT_OUT_OF_MEMORY);
    }
    return ptr;
}

void *nsio_c_malloc(size_t size) {
    atomic_store_explicit(&SHIM_CALLED, true, memory_order_relaxed);
    return check(malloc(size), size);
}

void *nsio_c_calloc(size_t count, size_t size) {
    // On overflow, `calloc` fails, which exits.
    return check(calloc(count, size), saturating_mul(count, size));
}

void *nsio_c_realloc(void *ptr, size_t size) {
    return check(realloc(ptr, size), size);
}

void nsio_c_free(void *ptr) {
    free(ptr);
}

#endif
