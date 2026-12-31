use quoth::preprocess::{
    PreprocessError, PreprocessOutput, PreprocessPipeline, PreprocessStage, PythonNormalizer,
    ZyphraTextNorm,
};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;

fn run_helper(
    python: &Path,
    script: &Path,
    input: &str,
    frontend_only: bool,
    pythonpath: Option<&Path>,
) -> Output {
    let mut command = Command::new(python);
    command
        .arg(script)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("PYTHONIOENCODING", "utf-8");
    if frontend_only {
        command.arg("--frontend-only");
    }
    if let Some(pythonpath) = pythonpath {
        command.env("PYTHONPATH", pythonpath);
    }
    let mut child = command.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn frontend_only_retains_domain_and_scientific_phases() {
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf();
    let script = repo.join("normalize.py");
    let dependencies = tempfile::tempdir().unwrap();
    // The PDF front end only needs ftfy.fix_text for these ASCII/Unicode
    // samples.  A tiny stub keeps this regression test independent of the
    // developer's virtualenv while still exercising the real normalize.py.
    fs::write(
        dependencies.path().join("ftfy.py"),
        "def fix_text(text):\n    return text\n",
    )
    .unwrap();
    let venv_python = repo.join(".venv/bin/python3");
    let python = if venv_python.is_file() {
        venv_python
    } else {
        PathBuf::from("python3")
    };
    let input = "H2O and NaCl are ∞. The study 4 that found NaCl.";
    let output = run_helper(&python, &script, input, true, Some(dependencies.path()));
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "water and sodium chloride are infinity. The study that found sodium chloride."
    );

    // Generic spoken-form phase B belongs to zyphra, not this frontend pass.
    let output = run_helper(
        &python,
        &script,
        "It costs $5.32.",
        true,
        Some(dependencies.path()),
    );
    assert!(output.status.success());
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "It costs $5.32.");
}

#[test]
fn zyphra_handles_empty_regional_and_unsupported_languages() {
    let expected = "It costs five dollars thirty two cents.";
    for language in ["", "en-US", " EN_us "] {
        let output = ZyphraTextNorm
            .preprocess("It costs $5.32.", language)
            .unwrap();
        assert_eq!(output.text, expected, "language {language:?}");
        assert!(output.generic_normalization_done);
    }

    // The crate's unsupported-language fallback is still a zyphra result;
    // rejecting the language here would bypass the stage in the pipeline.
    let output = ZyphraTextNorm.preprocess("first\n\nsecond", "fr").unwrap();
    assert_eq!(output.text, "first second");
    assert!(output.generic_normalization_done);
}

#[test]
fn broken_pipe_still_uses_full_python_fallback() {
    let directory = tempfile::tempdir().unwrap();
    let script = directory.path().join("normalize.py");
    fs::write(
        &script,
        "import sys\nif '--frontend-only' in sys.argv:\n    print('unrecognized arguments: --frontend-only', file=sys.stderr)\n    sys.exit(2)\nsys.stdout.write(sys.stdin.read().upper())\n",
    )
    .unwrap();
    let normalizer = PythonNormalizer::new(PathBuf::from("python3"), script);
    let input = "x".repeat(1024 * 1024);
    let output = normalizer.preprocess(&input, "en").unwrap();
    assert!(output.generic_normalization_done);
    assert_eq!(output.text, input.to_uppercase());
}

struct EmptyStage;

impl PreprocessStage for EmptyStage {
    fn preprocess(
        &self,
        _text: &str,
        _language: &str,
    ) -> Result<PreprocessOutput, PreprocessError> {
        Ok(PreprocessOutput::fully_normalized(""))
    }

    fn name(&self) -> &'static str {
        "empty"
    }
}

#[test]
fn empty_stage_output_does_not_erase_nonempty_input() {
    let pipeline = PreprocessPipeline::new(None, Arc::new(EmptyStage));
    assert_eq!(
        pipeline.preprocess("Keep this text.", "en").unwrap(),
        "Keep this text."
    );

    let pipeline = PreprocessPipeline::new(Some(Arc::new(EmptyStage)), Arc::new(EmptyStage));
    assert_eq!(
        pipeline.preprocess("Keep this text.", "en").unwrap(),
        "Keep this text."
    );
}

#[cfg(unix)]
#[test]
fn helper_stdio_is_forced_to_utf8() {
    use std::os::unix::fs::PermissionsExt;

    let directory = tempfile::tempdir().unwrap();
    let wrapper = directory.path().join("python-with-ascii-fallback");
    fs::write(
        &wrapper,
        "#!/bin/sh\nif [ \"$PYTHONIOENCODING\" != \"utf-8\" ]; then\n    PYTHONIOENCODING=ascii\nfi\nexport PYTHONIOENCODING\nexec python3 \"$@\"\n",
    )
    .unwrap();
    let mut permissions = fs::metadata(&wrapper).unwrap().permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&wrapper, permissions).unwrap();

    let script = directory.path().join("normalize.py");
    fs::write(
        &script,
        "# --frontend-only is supported\nimport sys\nsys.stdout.write(sys.stdin.read())\n",
    )
    .unwrap();
    let normalizer = PythonNormalizer::new(wrapper, script);
    let output = normalizer.preprocess("H₂O café", "en").unwrap();
    assert_eq!(output.text, "H₂O café");
}
