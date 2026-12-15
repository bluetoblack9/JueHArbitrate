fn main() {
    arbitrate_tools::sandbox::run_trampoline_if_requested();
    std::process::exit(arbitrate::cli::run_process());
}
