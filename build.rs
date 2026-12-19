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
    }
}
