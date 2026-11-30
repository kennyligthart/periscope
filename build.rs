fn main() {
    let config = slint_build::CompilerConfiguration::new().with_style("fluent".into());
    slint_build::compile_with_config("ui/app.slint", config).expect("Slint UI should compile");

    let mut res = winresource::WindowsResource::new();
    res.set_icon("ui/icon.ico");
    res.compile().expect("Windows resources should compile");
}
