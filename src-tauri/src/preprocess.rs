use crate::config::{helper_path, venv_python};
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::Arc;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum PreprocessError {
    #[error("unsupported preprocessing language: {0}")]
    UnsupportedLanguage(String),
    #[error("preprocessing process failed: {0}")]
    Process(String),
    #[error("preprocessing I/O failed: {0}")]
    Io(#[from] std::io::Error),
}

/// The text and whether a stage already performed generic spoken-form
/// normalization. This lets a legacy full Python normalizer act as a safe
/// fallback without feeding its output through zyphra twice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreprocessOutput {
    pub text: String,
    pub generic_normalization_done: bool,
}

impl PreprocessOutput {
    pub fn frontend_only(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            generic_normalization_done: false,
        }
    }

    pub fn fully_normalized(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            generic_normalization_done: true,
        }
    }
}

/// A provider-independent preprocessing stage. Stages receive the language so
/// a provider can share the same preprocessing pipeline.
pub trait PreprocessStage: Send + Sync {
    fn preprocess(&self, text: &str, language: &str) -> Result<PreprocessOutput, PreprocessError>;
    fn name(&self) -> &'static str;
}

/// Native Rust spoken-form normalization. The crate's prepass handles common
/// Markdown and mathematical notation before its language grammar runs.
#[derive(Clone, Copy, Debug, Default)]
pub struct ZyphraTextNorm;

impl PreprocessStage for ZyphraTextNorm {
    fn preprocess(&self, text: &str, language: &str) -> Result<PreprocessOutput, PreprocessError> {
        if !zyphra_textnorm::supported(language) {
            return Err(PreprocessError::UnsupportedLanguage(language.into()));
        }
        Ok(PreprocessOutput::fully_normalized(
            zyphra_textnorm::normalize(text, language),
        ))
    }

    fn name(&self) -> &'static str {
        "zyphra-textnorm"
    }
}

/// Adapter for the existing source-specific LaTeX/PDF/Markdown cleanup.
/// New helpers are called with `--frontend-only`; older helpers fall back to
/// their full normalization and are marked accordingly.
#[derive(Clone, Debug)]
pub struct PythonNormalizer {
    pub python: PathBuf,
    pub script: PathBuf,
}

impl PythonNormalizer {
    pub fn new(python: PathBuf, script: PathBuf) -> Self {
        Self { python, script }
    }

    pub fn from_environment() -> Option<Self> {
        let normalizer = Self::new(venv_python(), helper_path("normalize.py"));
        (normalizer.python.is_file() && normalizer.script.is_file()).then_some(normalizer)
    }

    fn run_with_input(&self, text: &str, frontend_only: bool) -> Result<Output, PreprocessError> {
        let mut command = Command::new(&self.python);
        command
            .arg(&self.script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if frontend_only {
            command.arg("--frontend-only");
        }
        let mut child = command.spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(text.as_bytes())?;
        }
        Ok(child.wait_with_output()?)
    }

    fn supports_frontend_only(&self) -> bool {
        fs::read_to_string(&self.script)
            .map(|source| source.contains("--frontend-only"))
            .unwrap_or(true)
    }
}

impl PreprocessStage for PythonNormalizer {
    fn preprocess(&self, text: &str, _language: &str) -> Result<PreprocessOutput, PreprocessError> {
        let supports_frontend_only = self.supports_frontend_only();
        let output = self.run_with_input(text, supports_frontend_only)?;
        if !output.status.success()
            && supports_frontend_only
            && looks_like_unknown_argument(&output.stderr)
        {
            // Older helpers may reject the new flag. Their full backend is a
            // safe fallback, but the pipeline must not normalize it again.
            let fallback = self.run_with_input(text, false)?;
            if fallback.status.success() {
                return Ok(PreprocessOutput::fully_normalized(
                    String::from_utf8_lossy(&fallback.stdout).into_owned(),
                ));
            }
            return Err(process_error("normalize.py", &fallback));
        }
        if !output.status.success() {
            return Err(process_error("normalize.py", &output));
        }
        let normalized = String::from_utf8_lossy(&output.stdout).into_owned();
        if supports_frontend_only {
            Ok(PreprocessOutput::frontend_only(normalized))
        } else {
            Ok(PreprocessOutput::fully_normalized(normalized))
        }
    }

    fn name(&self) -> &'static str {
        "normalize.py"
    }
}

fn looks_like_unknown_argument(stderr: &[u8]) -> bool {
    let message = String::from_utf8_lossy(stderr).to_ascii_lowercase();
    message.contains("unrecognized argument")
        || message.contains("unknown argument")
        || message.contains("unknown arguments")
}

fn process_error(program: &str, output: &Output) -> PreprocessError {
    PreprocessError::Process(format!(
        "{program} exited with {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    ))
}

/// Runs source front end first and generic spoken-form normalization second.
/// If an optional stage cannot handle the input, the last successfully cleaned
/// text is passed downstream rather than losing the utterance.
pub struct PreprocessPipeline {
    compatibility: Option<Arc<dyn PreprocessStage>>,
    spoken_form: Arc<dyn PreprocessStage>,
}

impl PreprocessPipeline {
    pub fn new(
        compatibility: Option<Arc<dyn PreprocessStage>>,
        spoken_form: Arc<dyn PreprocessStage>,
    ) -> Self {
        Self {
            compatibility,
            spoken_form,
        }
    }

    pub fn from_environment() -> Self {
        let compatibility = PythonNormalizer::from_environment()
            .map(|normalizer| Arc::new(normalizer) as Arc<dyn PreprocessStage>);
        Self::new(compatibility, Arc::new(ZyphraTextNorm))
    }

    pub fn preprocess(&self, text: &str, language: &str) -> Result<String, PreprocessError> {
        let cleaned = match &self.compatibility {
            Some(stage) => stage
                .preprocess(text, language)
                .unwrap_or_else(|_| PreprocessOutput::frontend_only(text)),
            None => PreprocessOutput::frontend_only(text),
        };
        if cleaned.generic_normalization_done {
            return Ok(cleaned.text);
        }
        Ok(self
            .spoken_form
            .preprocess(&cleaned.text, language)
            .map(|output| output.text)
            .unwrap_or(cleaned.text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn normalize(text: &str) -> String {
        ZyphraTextNorm.preprocess(text, "en").unwrap().text
    }

    #[test]
    fn golden_currency_and_numbers() {
        assert_eq!(
            normalize("It costs $5.32."),
            "It costs five dollars thirty two cents."
        );
        assert_eq!(normalize("I have 42 apples."), "I have forty two apples.");
    }

    #[test]
    fn golden_units_and_abbreviations() {
        let units = normalize("The package weighs 5 kg.");
        assert!(units.contains("five"), "{units}");
        assert!(units.contains("kilogram"), "{units}");
        let abbreviation = normalize("Dr. Smith arrived at 3 p.m.");
        assert!(!abbreviation.contains("Dr."), "{abbreviation}");
        assert!(abbreviation.contains("Smith"), "{abbreviation}");
    }

    #[test]
    fn golden_markdown_and_math() {
        assert_eq!(
            normalize("This is **really** important."),
            "This is really important."
        );
        let math = normalize("2 - 7 = -5");
        assert!(math.contains("minus"), "{math}");
        assert!(!math.contains(" - "), "{math}");
    }

    #[test]
    fn compatibility_failure_keeps_cleaned_input() {
        struct FailingStage;
        impl PreprocessStage for FailingStage {
            fn preprocess(
                &self,
                _text: &str,
                _language: &str,
            ) -> Result<PreprocessOutput, PreprocessError> {
                Err(PreprocessError::Process("unavailable".into()))
            }
            fn name(&self) -> &'static str {
                "failing"
            }
        }
        let pipeline = PreprocessPipeline::new(None, Arc::new(FailingStage));
        assert_eq!(pipeline.preprocess("Keep $5.", "en").unwrap(), "Keep $5.");
    }

    #[test]
    fn python_receives_frontend_only_and_zyphra_runs_once() {
        let directory = tempfile::tempdir().unwrap();
        let script = directory.path().join("normalize.py");
        fs::write(
            &script,
            "# --frontend-only is supported\nimport sys\nassert '--frontend-only' in sys.argv\nsys.stdout.write('frontend')\n",
        )
        .unwrap();
        let normalizer = PythonNormalizer::new(PathBuf::from("python3"), script);
        struct CountingStage(AtomicUsize);
        impl PreprocessStage for CountingStage {
            fn preprocess(
                &self,
                text: &str,
                _language: &str,
            ) -> Result<PreprocessOutput, PreprocessError> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(PreprocessOutput::fully_normalized(format!(
                    "normalized({text})"
                )))
            }
            fn name(&self) -> &'static str {
                "counting"
            }
        }
        let counting = Arc::new(CountingStage(AtomicUsize::new(0)));
        let pipeline = PreprocessPipeline::new(Some(Arc::new(normalizer)), counting.clone());
        assert_eq!(
            pipeline.preprocess("source", "en").unwrap(),
            "normalized(frontend)"
        );
        assert_eq!(counting.0.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn legacy_full_python_fallback_is_not_normalized_twice() {
        let directory = tempfile::tempdir().unwrap();
        let script = directory.path().join("normalize.py");
        fs::write(
            &script,
            "import sys\nsys.stdout.write(sys.stdin.read().upper())\n",
        )
        .unwrap();
        let normalizer = PythonNormalizer::new(PathBuf::from("python3"), script);
        struct FailingStage;
        impl PreprocessStage for FailingStage {
            fn preprocess(
                &self,
                _text: &str,
                _language: &str,
            ) -> Result<PreprocessOutput, PreprocessError> {
                panic!("zyphra must not run after full Python normalization")
            }
            fn name(&self) -> &'static str {
                "failing"
            }
        }
        let pipeline = PreprocessPipeline::new(Some(Arc::new(normalizer)), Arc::new(FailingStage));
        assert_eq!(pipeline.preprocess("legacy", "en").unwrap(), "LEGACY");
    }
}
