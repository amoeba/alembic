fn main() {
    #[cfg(all(target_os = "windows", target_env = "msvc"))]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/appicon.ico");
        res.compile().expect("Failed to embed app icon");
    }
}
