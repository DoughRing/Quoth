//! Provider-neutral TTS contract scaffold.
//!
//! The registry uses test doubles so these tests need neither a backend nor a
//! network. Kokoro remains the default local provider; HTTP is opt-in.

use std::collections::BTreeMap;

trait TtsProvider {
    fn synthesize(&self, text: &str) -> Result<String, String>;
}

struct MockProvider {
    label: String,
}

impl MockProvider {
    fn new(label: &str) -> Self {
        Self {
            label: label.into(),
        }
    }
}

impl TtsProvider for MockProvider {
    fn synthesize(&self, text: &str) -> Result<String, String> {
        Ok(format!("{}:{}", self.label, text))
    }
}

struct ProviderRegistry {
    default: String,
    providers: BTreeMap<String, Box<dyn TtsProvider>>,
}

impl ProviderRegistry {
    fn new() -> Self {
        let mut registry = Self {
            default: "kokoro".into(),
            providers: BTreeMap::new(),
        };
        // A test double stands in for the real local provider in this scaffold.
        registry.register("kokoro", MockProvider::new("kokoro"));
        registry
    }

    fn register<P: TtsProvider + 'static>(&mut self, name: &str, provider: P) {
        self.providers.insert(name.into(), Box::new(provider));
    }

    fn default_provider(&self) -> &str {
        &self.default
    }

    fn synthesize(&self, provider: Option<&str>, text: &str) -> Result<String, String> {
        let name = provider.unwrap_or(&self.default);
        self.providers
            .get(name)
            .ok_or_else(|| format!("unknown TTS provider: {name}"))?
            .synthesize(text)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct HttpProviderSettings {
    endpoint: String,
    api_key: Option<String>,
    timeout_ms: u64,
}

impl HttpProviderSettings {
    fn new(endpoint: &str) -> Self {
        Self {
            endpoint: endpoint.into(),
            api_key: None,
            timeout_ms: 30_000,
        }
    }

    fn requires_network(&self) -> bool {
        true
    }
}

#[test]
fn kokoro_is_the_default_provider() {
    let registry = ProviderRegistry::new();
    assert_eq!(registry.default_provider(), "kokoro");
    assert_eq!(registry.synthesize(None, "hello").unwrap(), "kokoro:hello");
}

#[test]
fn mock_provider_can_be_registered_without_changing_the_default() {
    let mut registry = ProviderRegistry::new();
    registry.register("mock", MockProvider::new("mock"));
    assert_eq!(
        registry.synthesize(Some("mock"), "hello").unwrap(),
        "mock:hello"
    );
    assert_eq!(registry.default_provider(), "kokoro");
}

#[test]
fn unknown_provider_is_an_error() {
    let registry = ProviderRegistry::new();
    assert!(registry.synthesize(Some("missing"), "hello").is_err());
}

#[test]
fn http_settings_are_configurable_and_credentials_are_optional() {
    let mut settings = HttpProviderSettings::new("https://tts.example.test/synthesize");
    assert_eq!(settings.endpoint, "https://tts.example.test/synthesize");
    assert_eq!(settings.api_key, None);
    assert!(settings.requires_network());

    settings.api_key = Some("test-token".into());
    settings.timeout_ms = 2_500;
    assert_eq!(settings.api_key.as_deref(), Some("test-token"));
    assert_eq!(settings.timeout_ms, 2_500);
}
