//! Map upstream capability links to the public BFF routes for the bound deployment.
use serde_json::Value;
use url::Url;

pub(super) fn download_route(path: &str) -> bool {
    let mut parts = path.split('/');
    matches!(parts.next(), Some("versions" | "exports"))
        && parts
            .next()
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
        && parts.next() == Some("generate_temp_url")
        && parts.next().is_none()
}

pub(super) struct Links<'a> {
    deployment: &'a Url,
    upstream: &'a Url,
    prefix: String,
    service: &'static str,
}
impl<'a> Links<'a> {
    pub(super) fn new(deployment: &'a Url, upstream: &'a Url, service: &str) -> Self {
        Self {
            deployment,
            upstream,
            prefix: format!(
                "{}/bff/{service}",
                deployment.origin().ascii_serialization()
            ),
            service: if service == "violations" {
                "violations"
            } else {
                "file_manage"
            },
        }
    }

    fn rewrite(&self, raw: &str) -> Option<String> {
        // URL parsers collapse dot segments. Reject ambiguous spellings before comparing paths.
        let literal = raw.split(['?', '#']).next()?;
        if literal.contains('\\')
            || raw.chars().any(char::is_control)
            || literal.split('/').any(|s| {
                let s = s.to_ascii_lowercase().replace("%2e", ".");
                s == "." || s == ".."
            })
        {
            return None;
        }
        let relative = raw.starts_with('/') && !raw.starts_with("//");
        let source = if relative {
            self.deployment.join(raw).ok()?
        } else {
            Url::parse(raw).ok()?
        };
        if !source.username().is_empty()
            || source.password().is_some()
            || !matches!(source.scheme(), "http" | "https")
        {
            return None;
        }
        let public = relative || source.origin() == self.deployment.origin();
        let internal = relative || source.origin() == self.upstream.origin();
        if !public && !internal {
            return None;
        }
        let path = source.path();
        let public_path = public
            .then(|| path.strip_prefix(self.deployment.path().trim_end_matches('/')))
            .flatten();
        let mounted = public_path
            .and_then(|s| s.strip_prefix('/'))
            .and_then(|s| s.strip_prefix(self.service));
        let backend_path = internal
            .then(|| path.strip_prefix(self.upstream.path().trim_end_matches('/')))
            .flatten();
        for p in [Some(path), public_path, mounted, backend_path]
            .into_iter()
            .flatten()
        {
            if self.service == "violations" {
                if matches!(p, "/get_violation_image" | "/get_violation_thumbnail") {
                    let query = source
                        .query()
                        .filter(|q| !q.is_empty())
                        .map(|q| format!("?{q}"))
                        .unwrap_or_default();
                    return Some(format!("{}{p}{query}", self.prefix));
                }
            } else if let Some(token) = p.strip_prefix("/download/temp/") {
                if source.query().is_none()
                    && source.fragment().is_none()
                    && token.split('.').count() == 3
                    && token.split('.').all(|s| {
                        !s.is_empty()
                            && s.bytes()
                                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                    })
                {
                    return Some(format!("{}{p}", self.prefix));
                }
            }
        }
        None
    }

    pub(super) fn apply(&self, data: &mut Value) -> bool {
        if self.service != "violations" {
            let Some(link) = data.get_mut("temp_url") else {
                return false;
            };
            return self.update(link);
        }
        let mut changed = false;
        match data {
            Value::Array(items) => {
                for item in items {
                    changed |= self.apply(item);
                }
            }
            Value::Object(fields) => {
                for (name, value) in fields {
                    changed |= if matches!(name.as_str(), "image_url" | "thumbnail_url") {
                        self.update(value)
                    } else {
                        self.apply(value)
                    };
                }
            }
            _ => {}
        }
        changed
    }
    fn update(&self, value: &mut Value) -> bool {
        let Some(rewritten) = value.as_str().and_then(|s| self.rewrite(s)) else {
            return false;
        };
        *value = Value::String(rewritten);
        true
    }
}
