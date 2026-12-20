//! Gives the Windows executable its icon and version information.

fn main() {
    println!("cargo:rerun-if-changed=assets/icon/icon.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon/icon.ico")
            .set("ProductName", "TableRustin")
            .set("FileDescription", "TableRustin database client")
            .set("CompanyName", "ptkrisnaanggara")
            .set(
                "LegalCopyright",
                "Copyright (c) 2026 ptkrisnaanggara. MIT License.",
            );
        if let Err(e) = res.compile() {
            println!("cargo:warning=could not embed the Windows icon: {e}");
        }
    }
}
