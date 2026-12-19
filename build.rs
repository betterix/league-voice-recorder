fn main() {
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        if std::path::Path::new("assets/icon.ico").exists() {
            res.set_icon("assets/icon.ico");
        }
        res.set("ProductName", "League Voice Recorder");
        res.set("FileDescription", "League of Legends Scrim Voice Recorder & Replay Synchronizer");
        res.set("OriginalFilename", "LeagueVoiceRecorder.exe");
        res.set("InternalName", "LeagueVoiceRecorder");
        res.set("CompanyName", "betterix");
        res.set("LegalCopyright", "Copyright (c) betterix (GPL-3.0-or-later)");
        // Manifest is already embedded by gpui-fast-windows.
        let _ = res.compile();

        // Suppress MinGW GCC's implicit default-manifest.o which conflicts with gpui's manifest
        // (prevents `ld.exe: .rsrc merge failure: multiple non-default manifests`).
        if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("gnu") {
            if let Ok(out_dir) = std::env::var("OUT_DIR") {
                let specs_path = std::path::Path::new(&out_dir).join("no-default-manifest.specs");
                let specs = "*endfile:\n\
%{mdaz-ftz:crtfastmath.o%s;Ofast|ffast-math|funsafe-math-optimizations:%{!shared:%{!mno-daz-ftz:crtfastmath.o%s}}} %{fvtable-verify=none:%s; fvtable-verify=preinit:vtv_end.o%s; fvtable-verify=std:vtv_end.o%s} crtend.o%s\n";
                if std::fs::write(&specs_path, specs).is_ok() {
                    println!("cargo:rustc-link-arg=-specs={}", specs_path.display());
                }
            }
        }
    }
}
