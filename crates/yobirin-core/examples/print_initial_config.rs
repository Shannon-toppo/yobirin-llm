//! 初回起動時に作る config.toml を表示する。`cargo run -p yobirin-core --example print_initial_config`
fn main() {
    let cfg = yobirin_core::Config::initial(std::path::Path::new(r"C:\models"));
    print!("{}", cfg.to_toml_string().unwrap());
}
