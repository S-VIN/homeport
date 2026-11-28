//! Whether a newer image is published: the registry is asked from the
//! server, the machine that downloads updates (with curl, as Docker
//! registries answer: an anonymous token first, then the manifest digest).
use crate::ssh::{Ssh, quote};

/// The manifest types a multi-platform image is published with.
const MANIFESTS: &str = "application/vnd.oci.image.index.v1+json, \
    application/vnd.docker.distribution.manifest.list.v2+json, \
    application/vnd.oci.image.manifest.v1+json, \
    application/vnd.docker.distribution.manifest.v2+json";

/// The digest the registry publishes `image` at now, asked from the server
/// (it is the one that downloads updates).
pub(crate) async fn published(ssh: &Ssh, image: &str) -> Option<String> {
    let (host, repository, tag) = reference(image)?;
    let url = format!("https://{host}/v2/{repository}/manifests/{tag}");
    let curl = "curl -sS --connect-timeout 10 --max-time 20";
    let head = |token: Option<&str>| {
        let auth = token.map_or_else(String::new, |t| {
            format!(" -H {}", quote(&format!("Authorization: Bearer {t}")))
        });
        format!(
            "{curl} -I -H {}{auth} {}",
            quote(&format!("Accept: {MANIFESTS}")),
            quote(&url)
        )
    };
    let mut headers = ssh.sh(&head(None)).await.ok()?;
    // Public images too want an anonymous token first.
    if status(&headers) == Some(401) {
        let challenge = header(&headers, "www-authenticate")?;
        let scope = param(challenge, "scope")
            .map_or_else(|| format!("repository:{repository}:pull"), str::to_owned);
        let mut command = format!("{curl} --get {}", quote(param(challenge, "realm")?));
        command += &format!(" --data-urlencode {}", quote(&format!("scope={scope}")));
        if let Some(service) = param(challenge, "service") {
            command += &format!(" --data-urlencode {}", quote(&format!("service={service}")));
        }
        let token = token(&ssh.sh(&command).await.ok()?)?;
        headers = ssh.sh(&head(Some(&token))).await.ok()?;
    }
    (status(&headers) == Some(200))
        .then(|| header(&headers, "docker-content-digest").map(str::to_owned))
        .flatten()
}

/// The registry, repository and tag of an image reference; `None` for one
/// pinned to a digest, which has no updates.
fn reference(image: &str) -> Option<(String, String, String)> {
    if image.contains('@') {
        return None;
    }
    let (name, tag) = match image.rsplit_once(':') {
        Some((name, tag)) if !tag.contains('/') => (name, tag),
        _ => (image, "latest"),
    };
    let (host, repository) = match name.split_once('/') {
        Some(("docker.io", repository)) => ("registry-1.docker.io", repository.to_owned()),
        Some((host, repository)) if host.contains(['.', ':']) || host == "localhost" => {
            (host, repository.to_owned())
        }
        Some(_) => ("registry-1.docker.io", name.to_owned()),
        None => ("registry-1.docker.io", format!("library/{name}")),
    };
    // Docker Hub's official images also live under library/.
    let repository = match (host, repository.contains('/')) {
        ("registry-1.docker.io", false) => format!("library/{repository}"),
        _ => repository,
    };
    Some((host.into(), repository, tag.into()))
}

/// The status code of the last response in curl's headers.
fn status(headers: &str) -> Option<u16> {
    let line = headers.lines().rfind(|l| l.starts_with("HTTP/"))?;
    line.split_whitespace().nth(1)?.parse().ok()
}
fn header<'a>(headers: &'a str, name: &str) -> Option<&'a str> {
    headers.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.trim().eq_ignore_ascii_case(name).then(|| value.trim())
    })
}
/// `key="value"` of a `WWW-Authenticate: Bearer …` challenge.
fn param<'a>(challenge: &'a str, key: &str) -> Option<&'a str> {
    let pattern = format!("{key}=\"");
    let start = challenge
        .match_indices(&pattern)
        .find(|(i, _)| *i == 0 || challenge[..*i].ends_with([' ', ',']))?
        .0
        + pattern.len();
    let len = challenge[start..].find('"')?;
    Some(&challenge[start..start + len])
}
/// The `"token"` of a registry's token answer.
fn token(json: &str) -> Option<String> {
    let rest = &json[json.find("\"token\"")? + 7..];
    let rest = rest
        .trim_start()
        .strip_prefix(':')?
        .trim_start()
        .strip_prefix('"')?;
    Some(rest[..rest.find('"')?].to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn image_references_name_their_registry() {
        let r = |image: &str| reference(image).map(|(h, r, t)| format!("{h} {r} {t}"));
        assert_eq!(
            r("ghcr.io/s-vin/homeport:latest").as_deref(),
            Some("ghcr.io s-vin/homeport latest")
        );
        assert_eq!(
            r("nginx").as_deref(),
            Some("registry-1.docker.io library/nginx latest")
        );
        assert_eq!(
            r("docker.io/nginx:1.27").as_deref(),
            Some("registry-1.docker.io library/nginx 1.27")
        );
        assert_eq!(
            r("owner/app:v2").as_deref(),
            Some("registry-1.docker.io owner/app v2")
        );
        assert_eq!(
            r("localhost:5000/app").as_deref(),
            Some("localhost:5000 app latest")
        );
        assert_eq!(r("ghcr.io/a/b@sha256:00"), None);
    }
    #[test]
    fn the_registry_answers_are_read() {
        let first = "HTTP/1.1 200 Connection established\r\n\r\nHTTP/2 401 \r\ncontent-type: application/json\r\n\
            www-authenticate: Bearer realm=\"https://ghcr.io/token\",service=\"ghcr.io\",scope=\"repository:s-vin/homeport:pull\"\r\n";
        assert_eq!(status(first), Some(401));
        let challenge = header(first, "WWW-Authenticate").unwrap();
        assert_eq!(param(challenge, "realm"), Some("https://ghcr.io/token"));
        assert_eq!(param(challenge, "service"), Some("ghcr.io"));
        assert_eq!(
            param(challenge, "scope"),
            Some("repository:s-vin/homeport:pull")
        );
        assert_eq!(
            token(r#"{"access_token": "x", "token" : "abc.def"}"#).as_deref(),
            Some("abc.def")
        );
        let ok = "HTTP/1.1 200 OK\r\nDocker-Content-Digest: sha256:12ab\r\n";
        assert_eq!(status(ok), Some(200));
        assert_eq!(header(ok, "docker-content-digest"), Some("sha256:12ab"));
    }
}
