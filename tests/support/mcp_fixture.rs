use std::path::Path;

pub fn mock_path() -> &'static Path {
    let path = Path::new(env!("CARGO_BIN_EXE_mcp-mock"));
    // Cargo may replace the executable on each invocation. On macOS the
    // first launch can take longer than the MCP handshake deadline. Check
    // that the new fixture starts and exits on EOF before timing real RPCs.
    #[cfg(target_os = "macos")]
    {
        static CHECK: std::sync::Once = std::sync::Once::new();
        CHECK.call_once(|| {
            let root = crate::support::TempRoot::new("mcp-fixture");
            let script = root.path.join("empty.json");
            std::fs::write(&script, "[]").unwrap();
            let output = crate::support::isolated_command(path)
                .arg(script)
                .output()
                .unwrap();
            assert!(
                output.status.success() && output.stdout.is_empty(),
                "{output:?}"
            );
        });
    }
    path
}
