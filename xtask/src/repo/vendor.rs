//! Vendor markstream-vue and its dependencies into `assets/vendor/`.
//!
//! The task:
//!
//! 1. Downloads each pinned npm tarball and checks it against the registry
//!    `dist.integrity` (sha512). It reads the files from the tarballs.
//! 2. Walks the markstream-vue module graph from `dist/index.js`.
//! 3. Rewrites bare imports to relative paths. Then no import map is needed.
//! 4. Writes `assets/manifest.json` with upstream and served SHA-384 pins.
//! 5. Writes `src/vendored.rs` (generated: bundle entries, eager modules).
//!
//! Downloads go through `curl`.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use sha2::{Digest as _, Sha384, Sha512};
use smop::prelude::*;
use smop::re::Regex;
use smop::serde_json::{Map, Value, json};

const CDN: &str = "https://cdn.jsdelivr.net/npm";
const REGISTRY: &str = "https://registry.npmjs.org";
const VENDOR: &str = "vendor";

/// name, npm package, version, upstream path, served path under `vendor/`.
const SINGLES: &[(&str, &str, &str, &str, &str)] = &[
    (
        "vue",
        "vue",
        "3.5.43",
        "dist/vue.runtime.esm-browser.prod.js",
        "vue/vue.runtime.esm-browser.prod.js",
    ),
    (
        "stream-markdown-parser",
        "stream-markdown-parser",
        "1.2.18",
        "dist/index.js",
        "stream-markdown-parser/index.js",
    ),
    (
        "markstream-core",
        "markstream-core",
        "2.0.16",
        "dist/index.js",
        "markstream-core/index.js",
    ),
    (
        "@floating-ui/dom",
        "@floating-ui/dom",
        "1.8.0",
        "dist/floating-ui.dom.browser.min.mjs",
        "floating-ui/dom.js",
    ),
    (
        "@floating-ui/core",
        "@floating-ui/core",
        "1.8.0",
        "dist/floating-ui.core.browser.min.mjs",
        "floating-ui/core.js",
    ),
];
const MARKSTREAM: (&str, &str) = ("markstream-vue", "2.0.16");
const MARKSTREAM_DIR: &str = "markstream-vue";
const MARKSTREAM_CSS: (&str, &str) = ("dist/index.css", "markstream-vue/index.css");

/// Optional peers stay bare. markstream catches the failed import.
const OPTIONAL_PEERS: &[&str] = &[
    "katex",
    "katex/dist/contrib/mhchem",
    "mermaid",
    "stream-diffs/markstream",
    "@terrastruct/d2",
];

/// An import specifier: the prefix (`import(`, `from`, `import`), then a
/// quoted string. `(` only after `import`: `Array.from("x")` is not an
/// import. Group 2 holds a double-quoted string, group 3 a single-quoted
/// one.
static SPEC: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(\bimport\s*\(\s*|(?:\bfrom|\bimport)\s*)(?:"([^"'\s]+)"|'([^"'\s]+)')"#)
        .unwrap_or_else(|err| unreachable!("the import regex compiles: {err}"))
});

/// One import: prefix, quote, specifier.
struct Import<'t> {
    prefix: &'t str,
    quote: char,
    spec: &'t str,
}

fn imports(text: &str) -> impl Iterator<Item = (std::ops::Range<usize>, Import<'_>)> {
    SPEC.captures_iter(text).filter_map(|caps| {
        let whole = caps.get(0)?;
        let prefix = caps.get(1)?.as_str();
        let (quote, spec) = caps
            .get(2)
            .map(|m| ('"', m.as_str()))
            .or_else(|| caps.get(3).map(|m| ('\'', m.as_str())))?;
        Some((
            whole.range(),
            Import {
                prefix,
                quote,
                spec,
            },
        ))
    })
}

fn sri(data: &[u8]) -> String {
    format!("sha384-{}", BASE64.encode(Sha384::digest(data)))
}

/// `posixpath.normpath` for relative paths.
fn normpath(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." if parts.last().is_some_and(|last| *last != "..") => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    if parts.is_empty() {
        ".".to_owned()
    } else {
        parts.join("/")
    }
}

fn dirname(path: &str) -> &str {
    path.rfind('/').map_or("", |i| &path[..i])
}

fn join(dir: &str, path: &str) -> String {
    if dir.is_empty() {
        path.to_owned()
    } else {
        format!("{dir}/{path}")
    }
}

/// `posixpath.relpath(path, start)` for relative, normal paths.
fn relpath(path: &str, start: &str) -> String {
    let to: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    let from: Vec<&str> = start.split('/').filter(|p| !p.is_empty()).collect();
    let common = to.iter().zip(&from).take_while(|(a, b)| a == b).count();
    let mut parts = vec![".."; from.len() - common];
    parts.extend(&to[common..]);
    if parts.is_empty() {
        ".".to_owned()
    } else {
        parts.join("/")
    }
}

/// Replaces each bare specifier in `targets` with a relative path.
pub fn rewrite(text: &str, served_path: &str, targets: &HashMap<&str, &str>) -> String {
    let here = dirname(served_path);
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for (range, import) in imports(text) {
        let Some(target) = targets.get(import.spec) else {
            continue;
        };
        let mut rel = relpath(target, here);
        if !rel.starts_with('.') {
            rel = format!("./{rel}");
        }
        out.push_str(&text[last..range.start]);
        out.push_str(import.prefix);
        out.push(import.quote);
        out.push_str(&rel);
        out.push(import.quote);
        last = range.end;
    }
    out.push_str(&text[last..]);
    out
}

/// Relative static imports of `path`, as served paths.
pub fn static_deps(text: &str, path: &str) -> Vec<String> {
    imports(text)
        .filter(|(_, import)| !import.prefix.contains('(') && import.spec.starts_with('.'))
        .map(|(_, import)| normpath(&join(dirname(path), import.spec)))
        .collect()
}

/// True when `path` stays inside the directory `root`. Both are plain
/// paths: `..` parts count, links do not.
pub fn inside(path: &Path, root: &Path) -> bool {
    let mut depth: i64 = 0;
    let Ok(rest) = path.strip_prefix(root) else {
        return false;
    };
    for part in rest.components() {
        match part {
            Component::Normal(_) => depth += 1,
            Component::ParentDir => depth -= 1,
            Component::CurDir => {}
            _ => return false,
        }
        if depth < 0 {
            return false;
        }
    }
    true
}

fn get(url: &str) -> Result<Vec<u8>> {
    let work = fs::temp_dir()?;
    let file = work.path().join("body");
    sh::cmd("curl")
        .args(["-fsSL", "--max-time", "120", "-o"])
        .arg(&file)
        .arg(url)
        .run()?;
    fs::read_bytes(&file)
}

/// The checked tarballs, by package and version: path -> bytes.
#[derive(Default)]
struct Tarballs(HashMap<(String, String), BTreeMap<String, Vec<u8>>>);

impl Tarballs {
    fn files(&mut self, package: &str, version: &str) -> Result<&BTreeMap<String, Vec<u8>>> {
        let key = (package.to_owned(), version.to_owned());
        if !self.0.contains_key(&key) {
            let name = package.replace('/', "%2F");
            let meta: Value =
                smop::serde_json::from_slice(&get(&format!("{REGISTRY}/{name}/{version}"))?)?;
            let url = meta["dist"]["tarball"]
                .as_str()
                .context("no dist.tarball")?;
            let data = get(url)?;
            let integrity = meta["dist"]["integrity"]
                .as_str()
                .context("no dist.integrity")?;
            let (algo, want) = integrity.split_once('-').unwrap_or((integrity, ""));
            ensure!(
                algo == "sha512",
                "{package}@{version}: unsupported integrity {algo}"
            );
            ensure!(
                BASE64.encode(Sha512::digest(&data)) == want,
                "{package}@{version}: tarball does not match the registry integrity"
            );
            let work = fs::temp_dir()?;
            let tgz = work.path().join("package.tgz");
            fs::write_bytes(&tgz, &data)?;
            let dir = work.path().join("x");
            archive::extract_tar_gz(&tgz, &dir)?;
            let package_dir = dir.join("package");
            let mut files = BTreeMap::new();
            for file in fs::walk(&package_dir)? {
                if file.is_file() {
                    let rel = file.strip_prefix(&package_dir)?;
                    let rel = rel
                        .components()
                        .map(|c| c.as_os_str().to_string_lossy())
                        .collect::<Vec<_>>()
                        .join("/");
                    files.insert(rel, fs::read_bytes(&file)?);
                }
            }
            self.0.insert(key.clone(), files);
        }
        self.0.get(&key).context("tarball cache")
    }

    fn fetch(&mut self, package: &str, version: &str, path: &str) -> Result<Vec<u8>> {
        self.files(package, version)?
            .get(path)
            .cloned()
            .with_context(|| format!("{package}@{version} has no {path}"))
    }
}

/// Served paths that the browser loads before `entry` runs.
fn eager_closure(files: &BTreeMap<String, (Vec<u8>, Value)>, entry: &str) -> Result<Vec<String>> {
    let mut seen: Vec<String> = Vec::new();
    let mut queue = VecDeque::from([entry.to_owned()]);
    while let Some(path) = queue.pop_front() {
        if seen.contains(&path) {
            continue;
        }
        let (data, _) = files
            .get(&path)
            .with_context(|| format!("no served file {path}"))?;
        queue.extend(static_deps(std::str::from_utf8(data)?, &path));
        seen.push(path);
    }
    seen.sort();
    Ok(seen)
}

fn rust_source(files: &BTreeMap<String, (Vec<u8>, Value)>, eager: &[String]) -> String {
    let mut lines: Vec<String> = [
        "// @generated by `cargo xtask vendor`. Do not edit.",
        "",
        "/// Served paths of the vendored files, sorted.",
        "#[cfg(test)]",
        "pub(crate) const VENDORED: &[&str] = &[",
    ]
    .map(str::to_owned)
    .to_vec();
    lines.extend(files.keys().map(|p| format!("    \"{VENDOR}/{p}\",")));
    lines.extend(
        [
            "];",
            "",
            "/// Vendored modules that load before the markstream entry runs.",
            "pub(crate) const EAGER_MODULES: &[&str] = &[",
        ]
        .map(str::to_owned),
    );
    lines.extend(eager.iter().map(|p| format!("    \"{VENDOR}/{p}\",")));
    lines.extend(
        [
            "];",
            "",
            "/// Expands to the bundle file list: the extra entries, then each",
            "/// vendored file.",
            "macro_rules! vendored_files {",
            "    ($($extra:expr),* $(,)?) => {",
            "        &[",
            "            $($extra,)*",
        ]
        .map(str::to_owned),
    );
    lines.extend(files.keys().map(|p| {
        format!("            (\"{VENDOR}/{p}\", include_bytes!(\"../assets/{VENDOR}/{p}\")),")
    }));
    lines.extend(
        [
            "        ]",
            "    };",
            "}",
            "pub(crate) use vendored_files;",
            "",
        ]
        .map(str::to_owned),
    );
    lines.join("\n")
}

/// Writes the vendored files and `assets/manifest.json`.
fn write_files(root: &Path, files: &BTreeMap<String, (Vec<u8>, Value)>) -> Result<()> {
    let assets = root.join("assets");
    let vendor_root = assets.join(VENDOR);
    fs::remove_if_exists(&vendor_root)?;
    for (served, (data, _)) in files {
        let dest: PathBuf = vendor_root.join(served);
        ensure!(
            inside(&dest, &vendor_root),
            "refusing to write outside {}: {served}",
            vendor_root.display()
        );
        fs::write_with_parents(&dest, data)?;
    }

    let mut manifest = Map::new();
    manifest.insert("homepage".into(), json!("https://markstream.simonhe.me"));
    manifest.insert("license".into(), json!("MIT (see assets/licenses/)"));
    manifest.insert(
        "notes".into(),
        json!(
            "Vendoring provenance. Not served. The files come from npm tarballs checked against \
             the registry sha512. 'upstream_integrity' pins the upstream bytes. 'integrity' pins \
             the served bytes after the bare-import rewrite."
        ),
    );
    let mut peers: Vec<&str> = OPTIONAL_PEERS.to_vec();
    peers.sort_unstable();
    manifest.insert("optional_peers".into(), json!(peers));
    manifest.insert(
        "files".into(),
        Value::Object(
            files
                .iter()
                .map(|(k, (_, v))| (format!("{VENDOR}/{k}"), v.clone()))
                .collect(),
        ),
    );
    let text = smop::serde_json::to_string_pretty(&Value::Object(manifest))?;
    fs::write_string(assets.join("manifest.json"), format!("{text}\n"))?;

    Ok(())
}

/// Runs the vendoring.
pub fn run(root: &Path) -> Result<()> {
    let targets: HashMap<&str, &str> = SINGLES.iter().map(|s| (s.0, s.4)).collect();
    let mut tarballs = Tarballs::default();
    let mut files: BTreeMap<String, (Vec<u8>, Value)> = BTreeMap::new();
    let mut add = |served: String,
                   upstream: &[u8],
                   out: Vec<u8>,
                   package: &str,
                   version: &str,
                   path: &str| {
        let source = json!({
            "package": package,
            "version": version,
            "source": format!("{CDN}/{package}@{version}/{path}"),
            "upstream_integrity": sri(upstream),
            "integrity": sri(&out),
            "rewritten": upstream != out.as_slice(),
        });
        files.insert(served, (out, source));
    };

    for (_, package, version, path, served) in SINGLES {
        let raw = tarballs.fetch(package, version, path)?;
        let out = rewrite(std::str::from_utf8(&raw)?, served, &targets);
        add(
            (*served).to_owned(),
            &raw,
            out.into_bytes(),
            package,
            version,
            path,
        );
    }

    let (package, version) = MARKSTREAM;
    let mut queue = vec!["dist/index.js".to_owned()];
    let mut seen = BTreeSet::new();
    while let Some(path) = queue.pop() {
        if !seen.insert(path.clone()) {
            continue;
        }
        ensure!(
            path.starts_with("dist/") && !path.split('/').any(|p| p == ".."),
            "import leaves dist/: {path}"
        );
        let raw = tarballs.fetch(package, version, &path)?;
        let text = std::str::from_utf8(&raw)?;
        for (_, import) in imports(text) {
            if import.spec.starts_with('.') {
                queue.push(normpath(&join(dirname(&path), import.spec)));
            } else {
                ensure!(
                    targets.contains_key(import.spec) || OPTIONAL_PEERS.contains(&import.spec),
                    "unknown bare import {:?} in {path}",
                    import.spec
                );
            }
        }
        let served = join(MARKSTREAM_DIR, &path["dist/".len()..]);
        let out = rewrite(text, &served, &targets);
        add(served, &raw, out.into_bytes(), package, version, &path);
    }

    let (css_path, css_served) = MARKSTREAM_CSS;
    let css = tarballs.fetch(package, version, css_path)?;
    add(
        css_served.to_owned(),
        &css,
        css.clone(),
        package,
        version,
        css_path,
    );

    write_files(root, &files)?;
    let eager = eager_closure(&files, &format!("{MARKSTREAM_DIR}/index.js"))?;
    fs::write_string(root.join("src/vendored.rs"), rust_source(&files, &eager))?;
    println!(
        "vendored {} files, {} eager modules",
        files.len(),
        eager.len()
    );
    Ok(())
}

/// Fails when `cargo xtask vendor` changed or added a file under `assets`
/// or `src/vendored.rs`.
pub fn unchanged(root: &Path) -> Result<()> {
    let status = sh::cmd("git")
        .args(["status", "--porcelain", "--", "assets", "src/vendored.rs"])
        .dir(root)
        .output()?;
    if !status.trim().is_empty() {
        println!("{}", status.trim_end());
    }
    ensure!(
        status.trim().is_empty(),
        "the vendored files differ from upstream"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn targets() -> HashMap<&'static str, &'static str> {
        HashMap::from([
            ("vue", "vue/vue.js"),
            ("@floating-ui/dom", "floating-ui/dom.js"),
        ])
    }

    #[test]
    fn rewrites_static_dynamic_and_side_effect_imports() {
        let src = r#"import{h}from"vue";import"vue";import("@floating-ui/dom");export*from"vue""#;
        assert_eq!(
            rewrite(src, "markstream-vue/utils/a.js", &targets()),
            r#"import{h}from"../../vue/vue.js";import"../../vue/vue.js";import("../../floating-ui/dom.js");export*from"../../vue/vue.js""#
        );
    }

    #[test]
    fn keeps_relative_and_optional_imports() {
        let src = r#"import"./x.js";import("katex");f("vue")"#;
        assert_eq!(rewrite(src, "m/a.js", &targets()), src);
    }

    #[test]
    fn ignores_from_calls() {
        let src = r#"Array.from("vue");x.from("vue")"#;
        assert_eq!(rewrite(src, "m/a.js", &targets()), src);
    }

    #[test]
    fn same_dir_target_gets_dot_slash() {
        assert_eq!(
            rewrite(r#"from"vue""#, "vue/other.js", &targets()),
            r#"from"./vue.js""#
        );
    }

    #[test]
    fn single_quotes_keep_their_quote() {
        assert_eq!(
            rewrite("from'vue'", "m/a.js", &targets()),
            "from'../vue/vue.js'"
        );
    }

    #[test]
    fn inside_refuses_paths_that_leave_the_root() {
        let root = Path::new("/r/vendor");
        assert!(inside(&root.join("a/b.js"), root));
        assert!(!inside(&root.join("../x.js"), root));
        assert!(!inside(Path::new("/etc/passwd"), root));
    }

    #[test]
    fn static_relative_deps_only() {
        let src = r#"import"./a.js";import("./lazy.js");import"vue";export{x}from"../b.js""#;
        assert_eq!(static_deps(src, "m/u/c.js"), ["m/u/a.js", "m/b.js"]);
    }

    #[test]
    fn paths_match_posixpath() {
        assert_eq!(normpath("a/./b/../c"), "a/c");
        assert_eq!(
            relpath("vue/vue.js", "markstream-vue/utils"),
            "../../vue/vue.js"
        );
        assert_eq!(relpath("vue/vue.js", "vue"), "vue.js");
    }
}
