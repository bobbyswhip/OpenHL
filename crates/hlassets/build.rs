//! Builds the ACL decompression bridge (native/acl_bridge.cpp + the vendored header-only
//! ACL 2.1 / RTM in native/acl) into a static library: Hogwarts Legacy's AnimSequences are
//! ACL-compressed (docs/design/runtime-assets.md, phase 3; src/decode/acl.rs).

fn main() {
    println!("cargo:rerun-if-changed=native/acl_bridge.cpp");
    let mut b = cc::Build::new();
    b.cpp(true)
        .file("native/acl_bridge.cpp")
        .include("native/acl/includes")
        .warnings(false);
    if b.get_compiler().is_like_msvc() {
        b.flag("/std:c++17").flag("/EHsc");
    } else {
        b.flag_if_supported("-std=c++17");
        // RC63 (Linux cross-build with Zig 0.17's clang): ACL 2.1's `X::template is_bound_to(...)` (no template
        // argument list) is an error by default in recent clang; it is valid code there, so keep it a warning.
        b.flag_if_supported("-Wno-error=missing-template-arg-list-after-template-kw");
    }
    // The decoder is hot and deterministic: always optimise it (debug builds included).
    b.opt_level(2).debug(false);
    b.compile("openhl_acl");
}
