fn main() {
    let args: Vec<String> = std::env::args().collect();
    std::process::exit(kmscon_stage::stage::run_cli(&args));
}
