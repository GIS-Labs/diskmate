fn main() {
    let config = slint_build::CompilerConfiguration::new()
        // Plain msgids in `lang/*/LC_MESSAGES/diskmate.po`, without a
        // per-component context.
        .with_default_translation_context(slint_build::DefaultTranslationContext::None)
        .with_bundled_translations("lang");
    slint_build::compile_with_config("ui/app-window.slint", config)
        .expect("failed to compile Slint UI");
}
