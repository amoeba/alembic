//! Moves the examples, and their stacks, out of the way of where acclient.exe is loaded.

fn main() {
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("gnu") {
        println!("cargo:rustc-link-arg-examples=-Wl,--image-base,0x10000000,--stack,0x80000");
    } else {
        println!("cargo:rustc-link-arg-examples=/BASE:0x10000000");
        println!("cargo:rustc-link-arg-examples=/STACK:0x80000");
    }
}
