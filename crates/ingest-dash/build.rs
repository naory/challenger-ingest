fn main() {
    println!("cargo::rustc-check-cfg=cfg(dash_bundle)");
    println!("cargo::rerun-if-changed=web/dist");
    if std::path::Path::new("web/dist/index.html").exists() {
        println!("cargo::rustc-cfg=dash_bundle");
    }
}
