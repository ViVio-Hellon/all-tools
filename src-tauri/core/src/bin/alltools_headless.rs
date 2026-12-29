//! 窓を持たない同じ入口(ブラウザ版・--status・--stop)。Linux の通し試験で使う。配らない。

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(alltools_core::cli::run(&args, None));
}
