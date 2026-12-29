//! `browser_save_page`: the agent's page as one HTML file. Its node makes it (see
//! page_save.rs); here it is masked and written.

use super::*;

pub(super) fn tool() -> Value {
    json!({
        "name": "browser_save_page",
        "description": "Save the current page as one self-contained HTML file (SingleFile): styles, images and fonts are inside, scripts, frames, audio and video are left out, so it looks the same offline and later. Returns the path of the file. The page is saved as it is now: dismiss cookie banners and open what should be seen first. Values of password, card and one-time-code fields are left out; everything else is in the file, also text the page has but does not show.",
        "inputSchema": {"type": "object", "properties": {
            "scroll": {"type": "boolean", "description": "Scroll through the page first, so that images that load late are there (default true)."}
        }, "additionalProperties": false},
        "annotations": {"title": "Save the page as one HTML file"}
    })
}

/// `values`, and how HTML spells them; the longest first.
fn html_spellings(values: &[String]) -> Vec<String> {
    let mut all = values.to_vec();
    for value in values {
        let text = value.replace('&', "&amp;");
        all.push(text.replace('<', "&lt;").replace('>', "&gt;"));
        all.push(text.replace('"', "&quot;"));
        all.push(text.replace('\'', "&#39;"));
        all.push(text);
    }
    all.sort();
    all.dedup();
    all.sort_by_key(|s| std::cmp::Reverse(s.len()));
    all
}

/// Writes the page to a new file in `dir`, readable by this user only.
fn write_page(dir: &Path, title: &str, html: &str) -> Result<PathBuf, String> {
    use std::io::Write as _;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let path = dir.join(format!(
        "{}-{}-{}.html",
        crate::page_save::file_stem(title),
        utc_stamp(secs),
        &uuid::Uuid::new_v4().simple().to_string()[..6]
    ));
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .and_then(|mut file| file.write_all(html.as_bytes()))
        .map_err(|e| format!("Could not write {}: {e}", path.display()))?;
    Ok(path)
}

impl State {
    pub(super) async fn save_page(&self, args: &Value) -> Result<String, String> {
        let (child, page_id, _, _) = self.current_page().await?;
        let session = self.page_session(&child.target.url, &page_id).await;
        let mut req = self
            .http
            .post(format!(
                "{}/api/pages/{}/save",
                child.target.url.trim_end_matches('/'),
                url_component(&page_id)
            ))
            .timeout(Duration::from_secs(150))
            .json(&json!({
                "session_id": session,
                "scroll": args["scroll"].as_bool().unwrap_or(true),
            }));
        if let Some(s) = self.secret_for(&child.target.url) {
            req = req.header("X-Browser-Cluster-Secret", s);
        }
        let res = req
            .send()
            .await
            .map_err(|e| format!("Could not reach the node: {e}"))?;
        let status = res.status();
        let page: Value = res.json().await.unwrap_or_default();
        let Some(html) = page["html"].as_str().filter(|_| status.is_success()) else {
            return Err(page["error"]
                .as_str()
                .map_or(format!("The node cannot save pages ({status})"), Into::into));
        };
        let filled = html_spellings(&self.filled.lock().unwrap());
        let html = secrets::redact_str(html, &filled);
        let title = secrets::redact_str(page["title"].as_str().unwrap_or_default(), &filled);
        let path = write_page(&self.out_dir.join("pages"), &title, &html)?;
        Ok(format!(
            "Saved \"{title}\" ({}) to {} ({} KiB, {} files of the page inside{}).",
            page["url"].as_str().unwrap_or("?"),
            path.display(),
            html.len().div_ceil(1024),
            page["files"].as_u64().unwrap_or(0),
            match page["failed"].as_u64().unwrap_or(0) {
                0 => String::new(),
                n => format!("; {n} could not be loaded and are missing"),
            }
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filled_values_are_masked_as_html_spells_them() {
        let filled = html_spellings(&["hunter&<2\"correct".to_string()]);
        for html in [
            "<p>hunter&amp;&lt;2\"correct",
            "<input value='hunter&amp;<2\"correct'>",
            "<input value=\"hunter&amp;<2&quot;correct\">",
        ] {
            let masked = secrets::redact_str(html, &filled);
            assert!(!masked.contains("hunter"), "{masked}");
        }
    }

    #[test]
    fn saved_pages_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = write_page(&dir.path().join("pages"), "A page", "<p>").unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(path.parent().unwrap()), 0o700);
    }
}
