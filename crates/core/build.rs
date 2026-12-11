fn main() {
    // We could implement `src/alloc.c` in Rust if it supported `+whole-archive` for rlibs:
    // <https://github.com/rust-lang/rust/issues/108081>
    // But: These are tiny stubs, so it's reasonable to implement it in c.
    println!("cargo::rerun-if-changed=src/alloc.c");
    let mut build = cc::Build::new();
    build
        .file("src/alloc.c")
        .std("c11")
        .link_lib_modifier("+whole-archive");
    let compiler = build.get_compiler();
    if compiler.is_like_msvc() && !compiler.is_like_clang_cl() {
        build.flag("/experimental:c11atomics");
    }
    build.compile("nsio_alloc");
}
