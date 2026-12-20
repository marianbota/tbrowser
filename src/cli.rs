use std::path::PathBuf;

use clap::{Parser, ValueEnum};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum ProtocolArg {
    /// Prefer KGP when available, fall back to Sixel
    #[default]
    Auto,
    /// Force Kitty Graphics Protocol (KGP)
    Kgp,
    /// Force Sixel graphics protocol
    Sixel,
}

#[derive(Debug, Parser)]
#[command(
    name = "tbrowser",
    about = "Run an unmodified Wayland browser inside a terminal or tuios pane via KGP or Sixel"
)]
pub struct Cli {
    /// Initial URL to open
    pub url: Option<String>,

    /// Browser to launch: chromium, firefox, epiphany, or a path (auto-detects if omitted)
    #[arg(long, value_name = "BROWSER")]
    pub browser: Option<String>,

    /// Image protocol to use: auto (prefer KGP, fall back to Sixel), kgp, or sixel
    #[arg(long, value_enum, default_value_t = ProtocolArg::Auto)]
    pub protocol: ProtocolArg,

    /// Use an ephemeral profile deleted on exit
    #[arg(long)]
    pub incognito: bool,

    /// Write diagnostic logs (and browser stderr) to a file
    #[arg(long, value_name = "PATH")]
    pub log: Option<PathBuf>,
}

/// Normalize user-entered URL text by trimming whitespace and prepending `https://`
/// when no supported scheme (`http://`, `https://`, `file://`, `about:`, `data:`) is present.
pub fn normalize_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "about:blank".to_string();
    }

    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("file://")
        || lower.starts_with("about:")
        || lower.starts_with("data:")
    {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_protocol_flag_defaults_to_auto_and_parses_variants() {
        let cli = Cli::try_parse_from(["tbrowser"]).unwrap();
        assert_eq!(cli.protocol, ProtocolArg::Auto);

        let cli = Cli::try_parse_from(["tbrowser", "--protocol", "kgp"]).unwrap();
        assert_eq!(cli.protocol, ProtocolArg::Kgp);

        let cli = Cli::try_parse_from(["tbrowser", "--protocol", "sixel"]).unwrap();
        assert_eq!(cli.protocol, ProtocolArg::Sixel);

        let cli = Cli::try_parse_from(["tbrowser", "--protocol", "auto"]).unwrap();
        assert_eq!(cli.protocol, ProtocolArg::Auto);

        assert!(Cli::try_parse_from(["tbrowser", "--protocol", "iterm"]).is_err());
    }

    #[test]
    fn bare_domain_gets_https() {
        assert_eq!(normalize_url("example.com"), "https://example.com");
        assert_eq!(
            normalize_url("  news.ycombinator.com/newest  "),
            "https://news.ycombinator.com/newest"
        );
    }

    #[test]
    fn explicit_schemes_are_preserved() {
        assert_eq!(normalize_url("http://localhost:8080"), "http://localhost:8080");
        assert_eq!(normalize_url("https://rust-lang.org"), "https://rust-lang.org");
        assert_eq!(normalize_url("HTTP://EXAMPLE.COM"), "HTTP://EXAMPLE.COM");
        assert_eq!(normalize_url("file:///tmp/index.html"), "file:///tmp/index.html");
        assert_eq!(normalize_url("about:blank"), "about:blank");
        assert_eq!(normalize_url("data:text/html,hi"), "data:text/html,hi");
    }

    #[test]
    fn empty_or_whitespace_becomes_about_blank() {
        assert_eq!(normalize_url(""), "about:blank");
        assert_eq!(normalize_url("   \t\n "), "about:blank");
    }
}
