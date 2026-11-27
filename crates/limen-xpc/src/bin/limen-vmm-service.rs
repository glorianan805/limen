fn main() {
    if let Err(error) = limen_xpc::run_vmm_service() {
        eprintln!("Limen VMM XPC service could not start: {error}");
        std::process::exit(1);
    }
}
