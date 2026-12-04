//! Собирает разметку окна на Slint в код Rust.

fn main() {
    let config = slint_build::CompilerConfiguration::new().with_style("fluent".into());
    slint_build::compile_with_config("ui/app.slint", config).expect("разметка окна не собралась");
}
