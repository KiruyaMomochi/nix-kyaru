fn main() {
    let args: Vec<String> = std::env::args().collect();
    std::process::exit(kmscon_stage::dissolve::run_cli(&args));
}
