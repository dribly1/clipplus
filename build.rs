fn main() {
    // Prefix holding the minimal static FFmpeg build (see scripts/build-ffmpeg.sh).
    println!("cargo:rerun-if-env-changed=CLIPPLUS_FFMPEG");
    println!("cargo:rerun-if-changed=native/enc.c");
    let prefix = std::env::var("CLIPPLUS_FFMPEG")
        .unwrap_or_else(|_| format!("{}/w64", std::env::var("HOME").unwrap()));
    cc::Build::new().file("native/enc.c").include(format!("{prefix}/include")).warnings(true).compile("cpenc");
    println!("cargo:rustc-link-search=native={prefix}/lib");
    // Icon and manifest.
    println!("cargo:rerun-if-changed=res");
    let res = format!("{}/app.res.o", std::env::var("OUT_DIR").unwrap());
    let ok = std::process::Command::new("x86_64-w64-mingw32-windres").current_dir("res").args(["app.rc", "-O", "coff", "-o", &res]).status();
    assert!(ok.expect("windres").success());
    println!("cargo:rustc-link-arg-bins={res}");
    for l in ["avformat", "avcodec", "swresample", "avutil"] {
        println!("cargo:rustc-link-lib=static={l}");
    }
    for l in ["mfuuid", "ole32", "strmiids", "user32", "bcrypt", "uuid"] {
        println!("cargo:rustc-link-lib={l}");
    }
}
