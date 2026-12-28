// Embeds icons/icon.ico as the Windows .exe icon; no-op on other OSes.
fn main() {
    println!("cargo:rerun-if-changed=icons/icon.ico");
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("icons/icon.ico");
        res.compile().expect("failed to embed Windows icon");
    }
}
