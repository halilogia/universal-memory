fn main() {
    if let Err(err) = universal_memory::mcp::run_stdio() {
        eprintln!("[universal-memory] fatal error: {err}");
        std::process::exit(1);
    }
}
