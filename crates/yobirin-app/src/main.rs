//! yobirin-llm — トレイ常駐アプリ本体。
//!
//! 段階 2 では、確認用の headless モード（`--headless`）だけがある。トレイは段階 4 で実装する。

mod engines;
mod headless;
mod paths;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--headless") {
        std::process::exit(headless::run(&args));
    }
    eprintln!("トレイは段階 4 で実装します。確認用には --headless を使ってください。");
    eprintln!("例: yobirin-llm --headless --config <config.toml> --script devices,r,w:5,s,q");
    std::process::exit(2);
}
