//! Minimal S3 client (AWS Signature Version 4): PUT, GET, DELETE and ListObjectsV2. Enough
//! for copy backups to AWS S3 and compatible stores (MinIO, Backblaze B2, Wasabi, ...).

use anyhow::{Context, Result, anyhow, bail};
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct S3Config {
    /// e.g. https://s3.eu-central-1.amazonaws.com or http://minio:9000
    pub endpoint: String,
    #[serde(default)]
    pub region: String,
    pub bucket: String,
    /// key prefix inside the bucket ("" or "rbackup/")
    #[serde(default)]
    pub prefix: String,
    pub access_key: String,
    #[serde(default)]
    pub secret_key: String,
    /// bucket in the path (MinIO and most self-hosted stores) instead of the host name
    #[serde(default)]
    pub path_style: bool,
}

pub struct S3 {
    cfg: S3Config,
    /// scheme://host[:port] of the requests
    base: String,
    host: String,
    http: ureq::Agent,
}

fn hex_sha256(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

fn hmac(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut m = <Hmac<Sha256> as KeyInit>::new_from_slice(key).expect("any key length");
    m.update(data);
    m.finalize().into_bytes().to_vec()
}

/// RFC 3986 encoding as SigV4 wants it ('/' kept in paths).
fn uri_encode(s: &str, keep_slash: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) || (keep_slash && b == b'/') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Signature over a canonical request; returns the Authorization header value.
#[allow(clippy::too_many_arguments)]
fn authorization(
    access: &str,
    secret: &str,
    region: &str,
    method: &str,
    path: &str,
    query: &[(String, String)],
    headers: &[(&str, String)],
    payload_hash: &str,
    amz_date: &str,
) -> String {
    let mut q: Vec<(String, String)> = query.iter().map(|(k, v)| (uri_encode(k, false), uri_encode(v, false))).collect();
    q.sort();
    let canonical_query = q.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("&");
    let mut h: Vec<(String, String)> = headers
        .iter()
        .map(|(k, v)| (k.to_ascii_lowercase(), v.trim().to_string()))
        .collect();
    h.sort();
    let canonical_headers: String = h.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
    let signed = h.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>().join(";");
    let canonical = format!("{method}\n{path}\n{canonical_query}\n{canonical_headers}\n{signed}\n{payload_hash}");
    let date = &amz_date[..8];
    let scope = format!("{date}/{region}/s3/aws4_request");
    let to_sign = format!("AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}", hex_sha256(canonical.as_bytes()));
    let k = hmac(format!("AWS4{secret}").as_bytes(), date.as_bytes());
    let k = hmac(&k, region.as_bytes());
    let k = hmac(&k, b"s3");
    let k = hmac(&k, b"aws4_request");
    let sig = hex::encode(hmac(&k, to_sign.as_bytes()));
    format!("AWS4-HMAC-SHA256 Credential={access}/{scope}, SignedHeaders={signed}, Signature={sig}")
}

fn xml_unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// Text of every <tag>...</tag> in `xml` (flat documents only, as S3 list responses are).
fn tags<'a>(xml: &'a str, tag: &str) -> Vec<&'a str> {
    let (open, close) = (format!("<{tag}>"), format!("</{tag}>"));
    let mut out = vec![];
    let mut rest = xml;
    while let Some(i) = rest.find(&open) {
        let after = &rest[i + open.len()..];
        let Some(j) = after.find(&close) else { break };
        out.push(&after[..j]);
        rest = &after[j + close.len()..];
    }
    out
}

impl S3 {
    pub fn new(cfg: S3Config) -> Result<S3> {
        let url = cfg.endpoint.trim().trim_end_matches('/');
        let (scheme, authority) = url
            .split_once("://")
            // host[:port] only: no user info, query or fragment that would change where requests go
            .filter(|(s, a)| {
                (*s == "http" || *s == "https") && !a.is_empty() && a.bytes().all(|b| b.is_ascii_alphanumeric() || b".-_:[]".contains(&b))
            })
            .ok_or_else(|| anyhow!("S3 endpoint must be http(s)://host[:port]"))?;
        if cfg.bucket.is_empty() || cfg.access_key.is_empty() || cfg.secret_key.is_empty() {
            bail!("S3 needs a bucket, an access key and a secret key");
        }
        if !crate::repo::valid_name(&cfg.bucket) || !crate::repo::safe_path_any_sep(&cfg.prefix) {
            bail!("S3 bucket: letters, digits, '.', '-', '_'; prefix: no '..'");
        }
        let host = if cfg.path_style {
            authority.to_string()
        } else {
            format!("{}.{authority}", cfg.bucket)
        };
        let http = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(std::time::Duration::from_secs(600)))
            .build()
            .new_agent();
        Ok(S3 {
            base: format!("{scheme}://{host}"),
            host,
            cfg,
            http,
        })
    }

    fn path(&self, key: &str) -> String {
        let key = uri_encode(&format!("{}{key}", self.cfg.prefix), true);
        if self.cfg.path_style {
            format!("/{}/{key}", self.cfg.bucket)
        } else {
            format!("/{key}")
        }
    }

    fn bucket_path(&self) -> String {
        if self.cfg.path_style {
            format!("/{}/", self.cfg.bucket)
        } else {
            "/".into()
        }
    }

    fn region(&self) -> &str {
        if self.cfg.region.is_empty() {
            "us-east-1"
        } else {
            &self.cfg.region
        }
    }

    /// Send a signed request; returns (status, body).
    fn send(&self, method: &str, path: &str, query: &[(String, String)], body: &[u8]) -> Result<(u16, Vec<u8>)> {
        self.send_etag(method, path, query, body).map(|(s, _, b)| (s, b))
    }

    /// Like `send`, plus the response's ETag header (multipart parts).
    fn send_etag(&self, method: &str, path: &str, query: &[(String, String)], body: &[u8]) -> Result<(u16, String, Vec<u8>)> {
        let amz_date = jiff::Timestamp::now().strftime("%Y%m%dT%H%M%SZ").to_string();
        let payload = hex_sha256(body);
        let headers = [
            ("host", self.host.clone()),
            ("x-amz-content-sha256", payload.clone()),
            ("x-amz-date", amz_date.clone()),
        ];
        let auth = authorization(
            &self.cfg.access_key,
            &self.cfg.secret_key,
            self.region(),
            method,
            path,
            query,
            &headers,
            &payload,
            &amz_date,
        );
        let qs = query
            .iter()
            .map(|(k, v)| format!("{}={}", uri_encode(k, false), uri_encode(v, false)))
            .collect::<Vec<_>>()
            .join("&");
        let url = if qs.is_empty() {
            format!("{}{path}", self.base)
        } else {
            format!("{}{path}?{qs}", self.base)
        };
        let req = ureq::http::Request::builder()
            .method(method)
            .uri(&url)
            .header("x-amz-content-sha256", &payload)
            .header("x-amz-date", &amz_date)
            .header("authorization", auth)
            .body(body.to_vec())?;
        let resp = self.http.run(req).with_context(|| format!("S3 {method} {path}"))?;
        let status = resp.status().as_u16();
        let etag = resp.headers().get("etag").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
        let body = resp.into_body().with_config().limit(1 << 30).read_to_vec()?;
        Ok((status, etag, body))
    }

    fn check(what: &str, (status, body): (u16, Vec<u8>)) -> Result<Vec<u8>> {
        if (200..300).contains(&status) {
            return Ok(body);
        }
        let text = String::from_utf8_lossy(&body);
        let code = tags(&text, "Code").first().map(|c| c.to_string()).unwrap_or_default();
        let msg = tags(&text, "Message").first().map(|c| xml_unescape(c)).unwrap_or_default();
        bail!("S3 {what}: HTTP {status} {code} {msg}")
    }

    pub fn put(&self, key: &str, data: &[u8]) -> Result<()> {
        Self::check(&format!("PUT {key}"), self.send("PUT", &self.path(key), &[], data)?)?;
        Ok(())
    }

    /// Upload an object of unknown size: `write` streams into it (multipart above one part).
    pub fn put_stream(&self, key: &str, write: &mut dyn FnMut(&mut dyn std::io::Write) -> Result<()>) -> Result<()> {
        let mut m = Multipart {
            s3: self,
            key,
            upload: None,
            parts: vec![],
            buf: Vec::new(),
        };
        let r = write(&mut m).and_then(|_| m.finish());
        if r.is_err()
            && let Some(id) = &m.upload
        {
            let _ = self.send("DELETE", &self.path(key), &[("uploadId".into(), id.clone())], b"");
        }
        r
    }

    pub fn get(&self, key: &str) -> Result<Vec<u8>> {
        Self::check(&format!("GET {key}"), self.send("GET", &self.path(key), &[], b"")?)
    }

    pub fn delete(&self, key: &str) -> Result<()> {
        let r = self.send("DELETE", &self.path(key), &[], b"")?;
        if r.0 == 404 {
            return Ok(());
        }
        Self::check(&format!("DELETE {key}"), r)?;
        Ok(())
    }

    /// Every object below the configured prefix: (key without the prefix, size).
    pub fn list(&self) -> Result<Vec<(String, u64)>> {
        let mut out = vec![];
        let mut token: Option<String> = None;
        loop {
            let mut q = vec![
                ("list-type".to_string(), "2".to_string()),
                ("prefix".to_string(), self.cfg.prefix.clone()),
            ];
            if let Some(t) = &token {
                q.push(("continuation-token".into(), t.clone()));
            }
            let body = Self::check("LIST", self.send("GET", &self.bucket_path(), &q, b"")?)?;
            let xml = String::from_utf8_lossy(&body);
            for c in tags(&xml, "Contents") {
                let key = tags(c, "Key").first().map(|k| xml_unescape(k)).unwrap_or_default();
                let size = tags(c, "Size").first().and_then(|s| s.parse().ok()).unwrap_or(0);
                if let Some(rel) = key.strip_prefix(&self.cfg.prefix) {
                    out.push((rel.to_string(), size));
                }
            }
            match (tags(&xml, "IsTruncated").first(), tags(&xml, "NextContinuationToken").first()) {
                (Some(&"true"), Some(t)) => token = Some(xml_unescape(t)),
                _ => break,
            }
        }
        Ok(out)
    }
}

/// Part size of multipart uploads. shortcut: 10000 parts cap an object at 640 GiB; raise the
/// part size if exports of larger restore points are needed.
const PART: usize = 64 << 20;

struct Multipart<'a> {
    s3: &'a S3,
    key: &'a str,
    upload: Option<String>,
    parts: Vec<String>,
    buf: Vec<u8>,
}

impl Multipart<'_> {
    fn flush_part(&mut self) -> Result<()> {
        let path = self.s3.path(self.key);
        if self.upload.is_none() {
            let body = S3::check(
                "start upload",
                self.s3.send("POST", &path, &[("uploads".into(), String::new())], b"")?,
            )?;
            let text = String::from_utf8_lossy(&body);
            let id = tags(&text, "UploadId")
                .first()
                .map(|s| xml_unescape(s))
                .context("no UploadId in reply")?;
            self.upload = Some(id);
        }
        let n = self.parts.len() + 1;
        let q = [
            ("partNumber".to_string(), n.to_string()),
            ("uploadId".to_string(), self.upload.clone().unwrap_or_default()),
        ];
        let (status, etag, body) = self.s3.send_etag("PUT", &path, &q, &self.buf)?;
        S3::check(&format!("upload part {n}"), (status, body))?;
        self.parts.push(etag);
        self.buf.clear();
        Ok(())
    }

    fn finish(&mut self) -> Result<()> {
        let Some(id) = self.upload.clone() else {
            // fits one part: a plain PUT
            return self.s3.put(self.key, &self.buf);
        };
        if !self.buf.is_empty() {
            self.flush_part()?;
        }
        let mut xml = String::from("<CompleteMultipartUpload>");
        for (i, e) in self.parts.iter().enumerate() {
            xml += &format!(
                "<Part><PartNumber>{}</PartNumber><ETag>{}</ETag></Part>",
                i + 1,
                e.replace('&', "&amp;").replace('<', "&lt;")
            );
        }
        xml += "</CompleteMultipartUpload>";
        let body = S3::check(
            "complete upload",
            self.s3
                .send("POST", &self.s3.path(self.key), &[("uploadId".into(), id)], xml.as_bytes())?,
        )?;
        // the reply can be 200 with an error document
        let text = String::from_utf8_lossy(&body);
        if let Some(code) = tags(&text, "Code").first() {
            bail!("S3 complete upload: {code}");
        }
        Ok(())
    }
}

impl std::io::Write for Multipart<'_> {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let n = data.len().min(PART - self.buf.len());
        self.buf.extend_from_slice(&data[..n]);
        if self.buf.len() == PART {
            self.flush_part().map_err(std::io::Error::other)?;
        }
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sigv4_matches_the_aws_example() {
        // "GET Object" example of the AWS Signature Version 4 documentation
        let empty = hex_sha256(b"");
        let auth = authorization(
            "AKIAIOSFODNN7EXAMPLE",
            "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            "us-east-1",
            "GET",
            "/test.txt",
            &[],
            &[
                ("Host", "examplebucket.s3.amazonaws.com".into()),
                ("Range", "bytes=0-9".into()),
                ("x-amz-content-sha256", empty.clone()),
                ("x-amz-date", "20130524T000000Z".into()),
            ],
            &empty,
            "20130524T000000Z",
        );
        assert_eq!(
            auth,
            "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request, \
             SignedHeaders=host;range;x-amz-content-sha256;x-amz-date, \
             Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
        );
    }

    #[test]
    fn list_response_parsing() {
        let xml = "<ListBucketResult><IsTruncated>true</IsTruncated><Contents><Key>p/a&amp;b</Key><Size>12</Size></Contents>\
                   <Contents><Key>p/c</Key><Size>3</Size></Contents><NextContinuationToken>t1</NextContinuationToken></ListBucketResult>";
        let keys: Vec<String> = tags(xml, "Contents").iter().map(|c| xml_unescape(tags(c, "Key")[0])).collect();
        assert_eq!(keys, ["p/a&b", "p/c"]);
        assert_eq!(tags(xml, "NextContinuationToken"), ["t1"]);
        assert_eq!(uri_encode("a b/c+d", true), "a%20b/c%2Bd");
    }

    #[test]
    fn endpoints() {
        let cfg = |e: &str, path_style| S3Config {
            endpoint: e.into(),
            bucket: "bk".into(),
            access_key: "a".into(),
            secret_key: "s".into(),
            prefix: "x/".into(),
            path_style,
            ..Default::default()
        };
        let s = S3::new(cfg("http://minio:9000/", true)).unwrap();
        assert_eq!(
            (s.base.as_str(), s.path("chunks/ab")),
            ("http://minio:9000", "/bk/x/chunks/ab".to_string())
        );
        let s = S3::new(cfg("https://s3.eu-central-1.amazonaws.com", false)).unwrap();
        assert_eq!(s.base, "https://bk.s3.eu-central-1.amazonaws.com");
        assert_eq!(s.path("format"), "/x/format");
        assert!(S3::new(cfg("ftp://x", true)).is_err());
        assert!(S3::new(cfg("http://x/path", true)).is_err());
        assert!(S3::new(cfg("http://user@169.254.169.254", true)).is_err());
        assert!(S3::new(cfg("http://x?y", true)).is_err());
        assert!(S3::new(cfg("http://[::1]:9000", true)).is_ok());
        assert!(S3::new(cfg("http://my_minio:9000", true)).is_ok());
    }
}
