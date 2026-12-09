use super::{compile::compile_all, sources::slangc};

#[test]
fn compiled_program_lists_the_modules_it_imports() {
    let compiled = compile_all(&slangc(), &["passes/opaque.slang"], |_| Vec::new())
        .remove(0)
        .expect("compiling the opaque program failed");

    for module in
        ["opaque.slang", "common.slang", "brdf.slang", "shadows.slang", "atmosphere.slang"]
    {
        assert!(
            compiled.dependencies.iter().any(|path| path.ends_with(module)),
            "{module} is missing from {:?}",
            compiled.dependencies
        );
    }
}
