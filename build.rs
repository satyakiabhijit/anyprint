fn main() {
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        res.set("ProductName", "Scan & Print");
        res.set(
            "FileDescription",
            "Photocopy-style Scan & Print utility for Canon USB printers",
        );
        res.set("LegalCopyright", "Copyright (c) 2026 Abhijit Satyaki");
        if let Err(err) = res.compile() {
            println!("cargo:warning=Failed to embed Windows icon resource: {err}");
        }
    }
}
