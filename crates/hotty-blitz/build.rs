//! The shared library names itself, so a program linked against it records
//! `libhotty_blitz.so` (or `@rpath/libhotty_blitz.dylib`), not the path it
//! was built at, and finds it through its rpath once installed.

fn main() {
    decode_fonts();
    match std::env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("linux") => println!("cargo:rustc-cdylib-link-arg=-Wl,-soname,libhotty_blitz.so"),
        Ok("macos") => {
            println!("cargo:rustc-cdylib-link-arg=-Wl,-install_name,@rpath/libhotty_blitz.dylib")
        }
        _ => {}
    }
}

/// The repository has the fonts as WOFF2, and the library as they are used:
/// decoding them takes tens of milliseconds, which a process's first
/// surface would wait for.
fn decode_fonts() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=fonts");
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    for file in std::fs::read_dir("fonts").expect("fonts/") {
        let path = file.expect("fonts/").path();
        if path.extension().is_none_or(|e| e != "woff2") {
            continue;
        }
        let woff2 = std::fs::read(&path).expect("a font");
        let ttf = wuff::decompress_woff2(&woff2).expect("a WOFF2 font");
        let name = path.file_stem().expect("a font's name");
        std::fs::write(out.join(name).with_extension("ttf"), ttf).expect("OUT_DIR");
    }
}
