//! Fixed English email message catalogue, deployment branding, and safe link
//! construction from configured deployment addresses.

use std::collections::HashMap;
use std::fmt;

use sap_store::{EmailMessageKind, valid_email_token};

/// Per-deployment email branding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmailBranding {
    /// Product or deployment name shown in messages.
    pub name: String,
    /// Optional absolute HTTPS or HTTP logo URL.
    pub logo_url: Option<String>,
    /// Primary accent colour as `#RRGGBB`.
    pub primary_color: String,
    /// Page background colour as `#RRGGBB`.
    pub background_color: String,
    /// Body text colour as `#RRGGBB`.
    pub text_color: String,
}

impl Default for EmailBranding {
    fn default() -> Self {
        Self {
            name: "SAP".into(),
            logo_url: None,
            primary_color: "#0f766e".into(),
            background_color: "#f8fafc".into(),
            text_color: "#111827".into(),
        }
    }
}

/// Configuration for fixed email messages, links, verification, and limits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmailMessagesConfig {
    /// Deployment branding.
    pub branding: EmailBranding,
    /// Public panel base URL used when building links.
    pub panel_url: Option<String>,
    /// Optional admin panel base URL; defaults to `panel_url`.
    pub admin_url: Option<String>,
    /// Optional support page URL included in message footers.
    pub support_url: Option<String>,
    /// Verification link lifetime in seconds.
    pub verification_ttl_seconds: u64,
    /// Minimum delay between verification resends in seconds; zero disables.
    pub verification_resend_seconds: u64,
    /// Maximum verification links issued per address in an hour.
    pub verification_resend_limit: u32,
    /// Maximum panel messages sent to one address per hour.
    pub address_hourly_limit: u32,
    /// Maximum panel messages sent by one tenant per hour.
    pub tenant_hourly_limit: u32,
    /// Admin recipients for optional admin alert seams.
    pub admin_addresses: Vec<String>,
    /// Message catalogue locale; only `en` is available now.
    pub locale: String,
}

impl Default for EmailMessagesConfig {
    fn default() -> Self {
        Self {
            branding: EmailBranding::default(),
            panel_url: None,
            admin_url: None,
            support_url: None,
            verification_ttl_seconds: 86_400,
            verification_resend_seconds: 300,
            verification_resend_limit: 3,
            address_hourly_limit: 5,
            tenant_hourly_limit: 100,
            admin_addresses: Vec::new(),
            locale: "en".into(),
        }
    }
}

impl EmailMessagesConfig {
    /// Validates branding, URLs, locale, and limit values.
    pub fn validate(&self) -> Result<(), String> {
        let name = self.branding.name.trim();
        if name.is_empty() || name.chars().count() > 100 || name.chars().any(char::is_control) {
            return Err("email brand name must contain 1 to 100 printable characters".into());
        }
        if let Some(url) = &self.branding.logo_url {
            validate_base_url("email brand_logo_url", url)?;
        }
        for (field, value) in [
            (
                "email brand_primary_color",
                self.branding.primary_color.as_str(),
            ),
            (
                "email brand_background_color",
                self.branding.background_color.as_str(),
            ),
            ("email brand_text_color", self.branding.text_color.as_str()),
        ] {
            validate_color(field, value)?;
        }
        for (field, value) in [
            ("email panel_url", self.panel_url.as_deref()),
            ("email admin_url", self.admin_url.as_deref()),
            ("email support_url", self.support_url.as_deref()),
        ] {
            if let Some(value) = value {
                validate_base_url(field, value)?;
            }
        }
        if self.verification_ttl_seconds == 0 {
            return Err("email verification_ttl_seconds must be positive".into());
        }
        if self.verification_resend_limit == 0 {
            return Err("email verification_resend_limit must be at least 1".into());
        }
        if self.address_hourly_limit == 0 {
            return Err("email address_hourly_limit must be at least 1".into());
        }
        if self.tenant_hourly_limit == 0 {
            return Err("email tenant_hourly_limit must be at least 1".into());
        }
        if self.locale != "en" {
            return Err(format!(
                "unsupported email locale '{}'; available locales: en",
                self.locale
            ));
        }
        Ok(())
    }
}

/// Validates and normalizes an absolute deployment base URL.
pub fn normalize_base_url(value: &str) -> Result<String, String> {
    let trimmed = value.trim();
    validate_base_url("email URL", trimmed)?;
    Ok(trimmed.trim_end_matches('/').to_owned())
}

fn validate_base_url(field: &str, value: &str) -> Result<(), String> {
    let parsed = url::Url::parse(value.trim())
        .map_err(|_| format!("{field} must be an absolute http or https URL"))?;
    if !matches!(parsed.scheme(), "http" | "https")
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(format!(
            "{field} must be an absolute http or https URL without credentials, query, or fragment"
        ));
    }
    Ok(())
}

fn validate_color(field: &str, value: &str) -> Result<(), String> {
    let bytes = value.as_bytes();
    if bytes.len() != 7 || bytes[0] != b'#' || !bytes[1..].iter().all(u8::is_ascii_hexdigit) {
        return Err(format!("{field} must be a #RRGGBB colour"));
    }
    Ok(())
}

/// Content rendering or link construction failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EmailContentError {
    /// Deployment configuration is incomplete or invalid.
    Configuration(String),
    /// Message values or template placeholders are invalid.
    Validation(String),
}

impl fmt::Display for EmailContentError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Configuration(message) | Self::Validation(message) => {
                formatter.write_str(message)
            }
        }
    }
}

impl std::error::Error for EmailContentError {}

/// One message template in a locale catalogue.
#[derive(Debug, Clone, Copy)]
pub struct MessageTemplate {
    /// Message type.
    pub kind: EmailMessageKind,
    /// Subject template.
    pub subject: &'static str,
    /// Plain-text body template.
    pub text: &'static str,
    /// HTML body template.
    pub html: &'static str,
}

/// A translation catalogue for one locale.
#[derive(Debug, Clone, Copy)]
pub struct EmailCatalog {
    /// Locale code.
    pub locale: &'static str,
    /// Fixed templates for every message type.
    pub templates: &'static [MessageTemplate],
}

impl EmailCatalog {
    /// Looks up one message template.
    #[must_use]
    pub fn template(&self, kind: EmailMessageKind) -> Option<&'static MessageTemplate> {
        self.templates.iter().find(|template| template.kind == kind)
    }
}

/// English catalogue; the first complete translation.
pub const ENGLISH_CATALOG: EmailCatalog = EmailCatalog {
    locale: "en",
    templates: &[
        MessageTemplate {
            kind: EmailMessageKind::VerifyEmail,
            subject: "Verify your email address for {{brand_name}}",
            text: "Verify your email address\n\nUse this link to verify your email address for {{brand_name}}:\n{{action_url}}\n\nThis link expires in {{expires_in}} and can be used once. If you did not request this email, ignore it.",
            html: "<h1>Verify your email address</h1><p>Use the link below to verify your email address for {{brand_name}}.</p><p><a href=\"{{action_url}}\">Verify email address</a></p><p>This link expires in {{expires_in}} and can be used once. If you did not request this email, you can ignore it.</p>",
        },
        MessageTemplate {
            kind: EmailMessageKind::TenantInvite,
            subject: "You have been invited to {{brand_name}}",
            text: "You have been invited to join {{brand_name}}.\n\nAccept the invitation:\n{{action_url}}",
            html: "<h1>You have been invited</h1><p>You have been invited to join {{brand_name}}.</p><p><a href=\"{{action_url}}\">Accept invitation</a></p>",
        },
        MessageTemplate {
            kind: EmailMessageKind::SignupApproved,
            subject: "Your {{brand_name}} sign-up was approved",
            text: "Your sign-up request for {{brand_name}} has been approved.\n\nSign in:\n{{action_url}}",
            html: "<h1>Sign-up approved</h1><p>Your sign-up request for {{brand_name}} has been approved.</p><p><a href=\"{{action_url}}\">Sign in</a></p>",
        },
        MessageTemplate {
            kind: EmailMessageKind::SignupRejected,
            subject: "Your {{brand_name}} sign-up request",
            text: "Your sign-up request for {{brand_name}} was not approved.\n\nLearn more:\n{{action_url}}",
            html: "<h1>Sign-up request update</h1><p>Your sign-up request for {{brand_name}} was not approved.</p><p><a href=\"{{action_url}}\">Learn more</a></p>",
        },
        MessageTemplate {
            kind: EmailMessageKind::TeamInvite,
            subject: "You have been invited to a {{brand_name}} team",
            text: "You have been invited to join a team on {{brand_name}}.\n\nAccept the invitation:\n{{action_url}}",
            html: "<h1>Team invitation</h1><p>You have been invited to join a team on {{brand_name}}.</p><p><a href=\"{{action_url}}\">Accept invitation</a></p>",
        },
        MessageTemplate {
            kind: EmailMessageKind::BudgetAlert,
            subject: "{{brand_name}} budget alert",
            text: "A budget alert was triggered for a tenant on {{brand_name}}.\n\nCurrent spend has reached: {{threshold_summary}}.\nView billing settings:\n{{action_url}}\n\nUnsubscribe from these alerts:\n{{unsubscribe_url}}",
            html: "<h1>Budget alert</h1><p>A budget alert was triggered for a tenant on {{brand_name}}.</p><p>Current spend has reached: {{threshold_summary}}.</p><p><a href=\"{{action_url}}\">View billing settings</a></p><p><a href=\"{{unsubscribe_url}}\">Unsubscribe from these alerts</a></p>",
        },
        MessageTemplate {
            kind: EmailMessageKind::SpendLimitReached,
            subject: "{{brand_name}} spend limit reached",
            text: "A tenant on {{brand_name}} has reached its configured spend limit.\n\nView billing settings:\n{{action_url}}",
            html: "<h1>Spend limit reached</h1><p>A tenant on {{brand_name}} has reached its configured spend limit.</p><p><a href=\"{{action_url}}\">View billing settings</a></p>",
        },
        MessageTemplate {
            kind: EmailMessageKind::TenantSuspended,
            subject: "Your {{brand_name}} tenant has been suspended",
            text: "The tenant for this message has been suspended on {{brand_name}}.\n\nReview tenant settings:\n{{action_url}}",
            html: "<h1>Tenant suspended</h1><p>The tenant for this message has been suspended on {{brand_name}}.</p><p><a href=\"{{action_url}}\">Review tenant settings</a></p>",
        },
        MessageTemplate {
            kind: EmailMessageKind::TenantDeleting,
            subject: "Your {{brand_name}} tenant is being deleted",
            text: "The tenant for this message is being deleted on {{brand_name}}.\n\nIf you did not expect this, review tenant settings:\n{{action_url}}",
            html: "<h1>Tenant deletion</h1><p>The tenant for this message is being deleted on {{brand_name}}.</p><p>If you did not expect this, <a href=\"{{action_url}}\">review tenant settings</a>.</p>",
        },
        MessageTemplate {
            kind: EmailMessageKind::CredentialCreated,
            subject: "A new credential was created for your {{brand_name}} tenant",
            text: "A new credential was created for a tenant on {{brand_name}}.\n\nReview security settings:\n{{action_url}}\n\nUnsubscribe from these notices:\n{{unsubscribe_url}}",
            html: "<h1>New credential created</h1><p>A new credential was created for a tenant on {{brand_name}}.</p><p><a href=\"{{action_url}}\">Review security settings</a></p><p><a href=\"{{unsubscribe_url}}\">Unsubscribe from these notices</a></p>",
        },
        MessageTemplate {
            kind: EmailMessageKind::CredentialExpiring,
            subject: "A {{brand_name}} credential is about to expire",
            text: "A credential for a tenant on {{brand_name}} is about to expire.\n\nReview security settings:\n{{action_url}}\n\nUnsubscribe from these notices:\n{{unsubscribe_url}}",
            html: "<h1>Credential expiring</h1><p>A credential for a tenant on {{brand_name}} is about to expire.</p><p><a href=\"{{action_url}}\">Review security settings</a></p><p><a href=\"{{unsubscribe_url}}\">Unsubscribe from these notices</a></p>",
        },
        MessageTemplate {
            kind: EmailMessageKind::AdminSignupWaiting,
            subject: "A new {{brand_name}} sign-up is waiting",
            text: "A new sign-up is waiting for review on {{brand_name}}.\n\nReview sign-ups:\n{{action_url}}\n\nUnsubscribe from these alerts:\n{{unsubscribe_url}}",
            html: "<h1>New sign-up waiting</h1><p>A new sign-up is waiting for review on {{brand_name}}.</p><p><a href=\"{{action_url}}\">Review sign-ups</a></p><p><a href=\"{{unsubscribe_url}}\">Unsubscribe from these alerts</a></p>",
        },
        MessageTemplate {
            kind: EmailMessageKind::AdminEmailFailing,
            subject: "{{brand_name}} email delivery is failing",
            text: "Email delivery is failing on {{brand_name}} and needs attention.\n\nReview email status:\n{{action_url}}\n\nUnsubscribe from these alerts:\n{{unsubscribe_url}}",
            html: "<h1>Email delivery is failing</h1><p>Email delivery is failing on {{brand_name}} and needs attention.</p><p><a href=\"{{action_url}}\">Review email status</a></p><p><a href=\"{{unsubscribe_url}}\">Unsubscribe from these alerts</a></p>",
        },
    ],
};

/// Returns the catalogue for a supported locale.
pub fn catalog_for_locale(locale: &str) -> Option<&'static EmailCatalog> {
    (ENGLISH_CATALOG.locale == locale).then_some(&ENGLISH_CATALOG)
}

/// Values supplied to a fixed template.
#[derive(Debug, Clone, Default)]
pub struct RenderValues {
    /// Configured action URL for the message.
    pub action_url: Option<String>,
    /// Configured unsubscribe URL for optional messages.
    pub unsubscribe_url: Option<String>,
    /// Optional budget threshold percentage.
    pub threshold_percent: Option<u32>,
    /// Optional coalesced budget alert amounts in tenant price USD.
    pub threshold_amounts_usd: Option<Vec<String>>,
    /// Human-readable expiry text; defaults from verification TTL.
    pub expires_in: Option<String>,
}

/// Rendered subject, text body, and HTML body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedEmail {
    /// Subject line.
    pub subject: String,
    /// Plain-text body.
    pub text_body: String,
    /// HTML body.
    pub html_body: String,
}

fn link_path(kind: EmailMessageKind) -> &'static str {
    match kind {
        EmailMessageKind::VerifyEmail => "/verify-email",
        EmailMessageKind::TenantInvite => "/invite",
        EmailMessageKind::SignupApproved | EmailMessageKind::SignupRejected => "/login",
        EmailMessageKind::TeamInvite => "/team/invites",
        EmailMessageKind::BudgetAlert | EmailMessageKind::SpendLimitReached => "/billing",
        EmailMessageKind::TenantSuspended | EmailMessageKind::TenantDeleting => "/",
        EmailMessageKind::CredentialCreated | EmailMessageKind::CredentialExpiring => "/security",
        EmailMessageKind::AdminSignupWaiting => "/signups",
        EmailMessageKind::AdminEmailFailing => "/email",
    }
}

fn link_base(
    config: &EmailMessagesConfig,
    kind: EmailMessageKind,
) -> Result<&str, EmailContentError> {
    let base = if kind.admin_message() {
        config.admin_url.as_deref().or(config.panel_url.as_deref())
    } else {
        config.panel_url.as_deref()
    };
    base.ok_or_else(|| {
        EmailContentError::Configuration(
            "email.panel_url or SAP_EMAIL_PANEL_URL is required to build email links".into(),
        )
    })
}

/// Builds a message action link from configured deployment addresses.
pub fn action_link(
    config: &EmailMessagesConfig,
    kind: EmailMessageKind,
    token: Option<&str>,
) -> Result<String, EmailContentError> {
    let base = link_base(config, kind)?.trim_end_matches('/');
    let path = link_path(kind);
    let mut url = if path == "/" {
        format!("{base}/")
    } else {
        format!("{base}{path}")
    };
    if let Some(token) = token {
        if !valid_email_token(token) {
            return Err(EmailContentError::Validation("invalid email token".into()));
        }
        url.push_str("?token=");
        url.push_str(token);
    }
    Ok(url)
}

/// Builds an unsubscribe link from configured deployment addresses.
pub fn unsubscribe_link(
    config: &EmailMessagesConfig,
    kind: EmailMessageKind,
    token: &str,
) -> Result<String, EmailContentError> {
    if !kind.optional() {
        return Err(EmailContentError::Validation(
            "message type cannot be unsubscribed".into(),
        ));
    }
    if !valid_email_token(token) {
        return Err(EmailContentError::Validation("invalid email token".into()));
    }
    let base = link_base(config, kind)?.trim_end_matches('/');
    Ok(format!("{base}/unsubscribe?token={token}"))
}

fn format_duration(seconds: u64) -> String {
    if seconds % 86_400 == 0 {
        let days = seconds / 86_400;
        if days == 1 {
            "1 day".into()
        } else {
            format!("{days} days")
        }
    } else if seconds % 3_600 == 0 {
        let hours = seconds / 3_600;
        if hours == 1 {
            "1 hour".into()
        } else {
            format!("{hours} hours")
        }
    } else {
        let minutes = seconds.div_ceil(60).max(1);
        if minutes == 1 {
            "1 minute".into()
        } else {
            format!("{minutes} minutes")
        }
    }
}

fn escape_html(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            other => escaped.push(other),
        }
    }
    escaped
}

fn render_template(
    template: &str,
    values: &HashMap<&str, String>,
    html: bool,
) -> Result<String, EmailContentError> {
    let mut output = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        output.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let end = after.find("}}").ok_or_else(|| {
            EmailContentError::Validation("unterminated template placeholder".into())
        })?;
        let name = after[..end].trim();
        let value = values.get(name).ok_or_else(|| {
            EmailContentError::Validation(format!("missing template value '{name}'"))
        })?;
        if html {
            output.push_str(&escape_html(value));
        } else {
            output.push_str(value);
        }
        rest = &after[end + 2..];
    }
    output.push_str(rest);
    Ok(output)
}

fn template_references(template: &str, name: &str) -> bool {
    template.contains(&format!("{{{{{name}}}}}"))
}

fn render_html_layout(config: &EmailMessagesConfig, subject: &str, body: &str) -> String {
    let branding = &config.branding;
    let logo = branding.logo_url.as_ref().map_or_else(String::new, |url| {
        format!(
            "<img src=\"{}\" alt=\"{}\" style=\"max-height:40px;max-width:200px;margin-bottom:12px\">",
            escape_html(url),
            escape_html(&branding.name)
        )
    });
    let support = config.support_url.as_ref().map_or_else(String::new, |url| {
        format!(
            " <a href=\"{}\" style=\"color:{}\">Support</a>",
            escape_html(url),
            escape_html(&branding.primary_color)
        )
    });
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>{subject}</title></head>\
         <body style=\"margin:0;padding:0;background:{background};color:{text};font-family:Arial,sans-serif\">\
         <table role=\"presentation\" width=\"100%\" cellpadding=\"0\" cellspacing=\"0\" \
         style=\"background:{background}\"><tr><td align=\"center\" style=\"padding:24px\">\
         <table role=\"presentation\" width=\"100%\" cellpadding=\"0\" cellspacing=\"0\" \
         style=\"max-width:600px;background:#ffffff;border-top:4px solid {primary};border-radius:6px\">\
         <tr><td style=\"padding:24px\">{logo}<p style=\"margin:0 0 16px;font-size:18px;font-weight:bold\">{brand}</p>\
         {body}</td></tr><tr><td style=\"padding:16px;font-size:12px;color:#6b7280\">{brand}{support}</td></tr>\
         </table></td></tr></table></body></html>",
        subject = escape_html(subject),
        background = escape_html(&branding.background_color),
        text = escape_html(&branding.text_color),
        primary = escape_html(&branding.primary_color),
        brand = escape_html(&branding.name),
    )
}

/// Renders one fixed message in text and HTML using deployment branding.
pub fn render_email(
    config: &EmailMessagesConfig,
    kind: EmailMessageKind,
    values: &RenderValues,
) -> Result<RenderedEmail, EmailContentError> {
    config
        .validate()
        .map_err(EmailContentError::Configuration)?;
    let catalog = catalog_for_locale(&config.locale).ok_or_else(|| {
        EmailContentError::Configuration(format!("unsupported email locale '{}'", config.locale))
    })?;
    let template = catalog
        .template(kind)
        .ok_or_else(|| EmailContentError::Validation("message template is missing".into()))?;

    let mut context: HashMap<&str, String> = HashMap::new();
    context.insert("brand_name", config.branding.name.trim().to_owned());
    let action_url = values.action_url.clone().ok_or_else(|| {
        EmailContentError::Validation("action_url is required for this message".into())
    })?;
    context.insert("action_url", action_url);
    if let Some(unsubscribe_url) = &values.unsubscribe_url {
        context.insert("unsubscribe_url", unsubscribe_url.clone());
    }
    let expires = values
        .expires_in
        .clone()
        .unwrap_or_else(|| format_duration(config.verification_ttl_seconds));
    context.insert("expires_in", expires);
    if let Some(amounts) = &values.threshold_amounts_usd {
        let summary = amounts
            .iter()
            .map(|amount| format!("${amount}"))
            .collect::<Vec<_>>()
            .join(", ");
        context.insert("threshold_summary", format!("alert thresholds {summary}"));
    } else if let Some(percent) = values.threshold_percent {
        context.insert(
            "threshold_summary",
            format!("{percent}% of the configured budget"),
        );
    }
    if (template_references(template.subject, "unsubscribe_url")
        || template_references(template.text, "unsubscribe_url")
        || template_references(template.html, "unsubscribe_url"))
        && !context.contains_key("unsubscribe_url")
    {
        return Err(EmailContentError::Validation(
            "unsubscribe_url is required for optional messages".into(),
        ));
    }

    let subject = render_template(template.subject, &context, false)?;
    let text_body_template = render_template(template.text, &context, false)?;
    let html_body_template = render_template(template.html, &context, true)?;
    let support_line = config
        .support_url
        .as_ref()
        .map_or_else(String::new, |url| format!("\n{url}"));
    let text_body = format!(
        "{}\n\n--\n{}{}",
        text_body_template.trim_end(),
        config.branding.name.trim(),
        support_line
    );
    let html_body = render_html_layout(config, &subject, &html_body_template);
    Ok(RenderedEmail {
        subject,
        text_body,
        html_body,
    })
}

/// Renders a development preview with safe placeholder links and values.
pub fn preview_email(
    kind: EmailMessageKind,
    config: &EmailMessagesConfig,
) -> Result<RenderedEmail, EmailContentError> {
    let mut config = config.clone();
    if config.panel_url.is_none() {
        config.panel_url = Some("https://panel.example.invalid".into());
    }
    let action = action_link(&config, kind, Some("preview-token"))?;
    let unsubscribe = if kind.optional() {
        Some(unsubscribe_link(
            &config,
            kind,
            "preview-unsubscribe-token",
        )?)
    } else {
        None
    };
    render_email(
        &config,
        kind,
        &RenderValues {
            action_url: Some(action),
            unsubscribe_url: unsubscribe,
            threshold_percent: Some(80),
            threshold_amounts_usd: None,
            expires_in: None,
        },
    )
}

/// Lists every placeholder name used by a template, for catalogue checks.
#[must_use]
pub fn template_placeholders(template: &str) -> Vec<&str> {
    let mut names = Vec::new();
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            break;
        };
        let name = after[..end].trim();
        if !names.contains(&name) {
            names.push(name);
        }
        rest = &after[end + 2..];
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_config() -> EmailMessagesConfig {
        EmailMessagesConfig {
            branding: EmailBranding {
                name: "Example Deployment".into(),
                logo_url: Some("https://static.example.test/logo.svg".into()),
                primary_color: "#112233".into(),
                background_color: "#f0f1f2".into(),
                text_color: "#202020".into(),
            },
            panel_url: Some("https://panel.example.test".into()),
            admin_url: Some("https://admin.example.test".into()),
            support_url: Some("https://support.example.test".into()),
            ..EmailMessagesConfig::default()
        }
    }

    #[test]
    fn english_catalog_has_fixed_text_and_html_for_every_message_type() {
        assert_eq!(ENGLISH_CATALOG.templates.len(), EmailMessageKind::ALL.len());
        for kind in EmailMessageKind::ALL {
            let template = ENGLISH_CATALOG
                .template(*kind)
                .unwrap_or_else(|| panic!("missing template for {}", kind.as_str()));
            assert!(!template.subject.trim().is_empty());
            assert!(!template.text.trim().is_empty());
            assert!(!template.html.trim().is_empty());
            assert!(template.html.contains('<') && template.html.contains('>'));
            let rendered = preview_email(*kind, &test_config()).unwrap();
            assert!(!rendered.subject.contains("{{"));
            assert!(!rendered.text_body.contains("{{"));
            assert!(!rendered.html_body.contains("{{"));
            assert!(rendered.subject.contains("Example Deployment"));
            assert!(
                rendered
                    .html_body
                    .contains("https://static.example.test/logo.svg")
            );
            if kind.optional() {
                assert!(rendered.text_body.contains("/unsubscribe?token="));
                assert!(rendered.html_body.contains("/unsubscribe?token="));
            } else {
                assert!(!rendered.text_body.contains("/unsubscribe?token="));
                assert!(!rendered.html_body.contains("/unsubscribe?token="));
            }
        }
    }

    #[test]
    fn templates_only_use_safe_placeholders() {
        let allowed = [
            "brand_name",
            "action_url",
            "unsubscribe_url",
            "expires_in",
            "threshold_percent",
            "threshold_summary",
        ];
        for kind in EmailMessageKind::ALL {
            let template = ENGLISH_CATALOG.template(*kind).unwrap();
            for value in [template.subject, template.text, template.html] {
                for placeholder in template_placeholders(value) {
                    assert!(
                        allowed.contains(&placeholder),
                        "{} uses unexpected placeholder {placeholder}",
                        kind.as_str()
                    );
                }
            }
        }
    }

    #[test]
    fn links_come_from_configured_addresses_and_branding_is_escaped() {
        let mut config = test_config();
        assert_eq!(
            action_link(&config, EmailMessageKind::VerifyEmail, Some("a-token")).unwrap(),
            "https://panel.example.test/verify-email?token=a-token"
        );
        assert_eq!(
            action_link(&config, EmailMessageKind::TenantInvite, None).unwrap(),
            "https://panel.example.test/invite"
        );
        assert_eq!(
            action_link(&config, EmailMessageKind::AdminSignupWaiting, None).unwrap(),
            "https://admin.example.test/signups"
        );
        assert_eq!(
            unsubscribe_link(&config, EmailMessageKind::BudgetAlert, "unsubscribe-token").unwrap(),
            "https://panel.example.test/unsubscribe?token=unsubscribe-token"
        );
        config.branding.name = "A <Brand> & Co".into();
        let rendered = render_email(
            &config,
            EmailMessageKind::VerifyEmail,
            &RenderValues {
                action_url: Some(
                    action_link(&config, EmailMessageKind::VerifyEmail, Some("tok")).unwrap(),
                ),
                ..RenderValues::default()
            },
        )
        .unwrap();
        assert!(rendered.html_body.contains("A &lt;Brand&gt; &amp; Co"));
        assert!(!rendered.html_body.contains("A <Brand>"));
        assert!(rendered.subject.contains("A <Brand> & Co"));
    }

    #[test]
    fn invalid_branding_and_missing_panel_address_fail_closed() {
        let mut config = test_config();
        config.panel_url = None;
        assert!(matches!(
            action_link(&config, EmailMessageKind::VerifyEmail, None),
            Err(EmailContentError::Configuration(_))
        ));
        config = test_config();
        config.branding.primary_color = "red".into();
        assert!(config.validate().is_err());
        config = test_config();
        config.panel_url = Some("http://user:secret@panel.example.test".into());
        assert!(config.validate().is_err());
    }
}
