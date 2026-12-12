//! `build.gradle` / `build.gradle.kts` → `jrs.toml`.
//!
//! Gradle build scripts are programs, so parsing one exactly would mean running
//! Gradle. jrs does not. What happens instead is line-oriented pattern extraction
//! over the conventional declarative subset, and everything jrs cannot read
//! confidently is reported rather than guessed at (SPEC §11.3).
//!
//! Version catalogs are the exception to "programs are unreadable": a
//! `libs.versions.toml` is declarative, so `libs.foo.bar` references are resolved
//! through it.

use std::collections::BTreeMap;
use std::path::Path;

use super::gradle_vars::{self, Unread, Variables};
use super::{Migration, Report, Source};
use crate::compile::lang::Language;
use crate::error::{IoResultExt, Result};
use crate::manifest::{self, Dependency, Exclusion, Manifest, Placeholder};
use crate::resolve::coord::{Ga, OS_CLASSIFIER};

pub(super) const PREAMBLE: &str = "Gradle migration is approximate. jrs reads the declarative \
                        parts of a build script by pattern, not by running Gradle, \
                        so review the manifest below before relying on it.";

/// Configurations that land on the main classpath.
const MAIN_CONFIGS: &[&str] = &["implementation", "api", "compile"];

/// Compiled against but not shipped: `compile-only`.
const COMPILE_ONLY_CONFIGS: &[&str] = &["compileOnly", "compileOnlyApi", "providedCompile"];

/// Shipped and run with, but not compiled against: `runtime-only`. The old
/// `runtime` configuration, gone since Gradle 7, meant the same.
const RUNTIME_ONLY_CONFIGS: &[&str] = &["runtimeOnly", "runtime"];

/// Annotation processors. jrs has no processor path (SPEC §1.2), but `javac`
/// runs a processor it finds on the compile classpath, so these become
/// compile-only dependencies.
const PROCESSOR_CONFIGS: &[&str] = &["annotationProcessor"];

/// Configurations that land on the test classpath.
const TEST_CONFIGS: &[&str] = &[
    "testImplementation",
    "testApi",
    "testCompileOnly",
    "testRuntimeOnly",
    "testCompile",
    "testRuntime",
];

/// Configurations jrs knows about but has nowhere to put.
const REPORTED_CONFIGS: &[&str] = &[
    "testAnnotationProcessor",
    "kapt",
    "developmentOnly",
    "providedRuntime",
];

/// Translate `build_file`, with `settings.gradle` and a version catalog from
/// `root` when they are there.
///
/// # Errors
///
/// [`JrsError::Io`](crate::error::JrsError::Io) if `build_file` cannot be read.
/// Everything jrs cannot read in it goes into the report, not an error.
pub fn migrate(build_file: &Path, root: &Path) -> Result<Migration> {
    migrate_with(build_file, root, None)
}

/// What a subproject's translation takes from the build it is part of
/// (`specs/WORKSPACES.md` §8.2).
pub(super) struct Subproject<'a> {
    /// The directory `settings.gradle`, the version catalog and
    /// `gradle.properties` are in.
    pub settings_root: &'a Path,
    /// The project's name: its directory's, as Gradle names it.
    pub name: String,
    /// The bodies of the root script's `subprojects { }` and
    /// `allprojects { }` blocks, read after the project's own script, so
    /// that its own settings come first.
    pub shared: String,
}

/// [`migrate`], for the root project (`None`) or one of a multi-project
/// build's subprojects, whose `project(":x")` dependencies become module
/// dependencies with the Gradle path as their `path`.
pub(super) fn migrate_with(
    build_file: &Path,
    root: &Path,
    subproject: Option<&Subproject>,
) -> Result<Migration> {
    let mut report = Report {
        preamble: Some(PREAMBLE.to_string()),
        ..Report::default()
    };

    let own = strip_comments(&std::fs::read_to_string(build_file).path(build_file)?);
    let script = match subproject {
        Some(sub) if !sub.shared.is_empty() => format!("{own}\n{}", sub.shared),
        _ => own,
    };
    let settings_root = subproject.map_or(root, |s| s.settings_root);
    let settings = match subproject {
        Some(sub) => Settings {
            root_project_name: Some(sub.name.clone()),
            includes: Vec::new(),
        },
        None => read_settings(root, &mut report),
    };
    let catalog = read_catalog(settings_root, &mut report);
    let kotlin_dsl = build_file.extension().is_some_and(|e| e == "kts");
    let mut vars = Variables::read(&script, settings_root, kotlin_dsl);

    let name = settings
        .root_project_name
        .clone()
        .or_else(|| {
            root.canonicalize()
                .ok()?
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| "app".to_string());

    let version = read_version(&script, &vars, &mut report);

    let mut out = manifest::blank(&name, &version, root);
    report.migrated(format!("project.name = {name}"));
    out.group = read_group(&script, &vars, &mut report);

    let plugins = read_plugins(&script, &catalog, &mut vars);
    read_java(&script, &mut out, &mut report);
    // Before the dependencies: `kotlin("reflect")` takes [kotlin]'s version.
    read_kotlin(&script, &plugins, &mut out, &mut report);
    read_main_class(&script, &mut out, &mut report);
    // Before the dependencies: whether anything manages versions decides
    // whether a coordinate without one can be migrated.
    read_managed(
        &script,
        &plugins,
        &catalog,
        &mut vars,
        &mut out,
        &mut report,
    );
    read_dependencies(
        &script,
        &catalog,
        &mut vars,
        &mut out,
        &mut report,
        subproject.is_some(),
    );
    // After them: `groovy` and `scala` take their library's version.
    read_library_languages(&plugins, &mut out, &mut report);
    read_jvm_args(&script, &mut vars, &mut out, &mut report);
    super::gradle_tasks::read_jvm_environment(&script, &vars, &mut out, &mut report);
    read_jar_manifest(&script, &mut out, &mut report);
    read_resources(&script, &vars, &mut out, &mut report);
    read_proguard(&plugins, &mut out, &mut report);
    read_shadow(&script, &plugins, &mut out, &mut report);
    super::gradle_repos::read(&script, &mut out, &mut report);
    let paths = super::gradle_generated::Paths::read(&script);
    let openapi = plugins
        .iter()
        .find(|p| p.id == super::gradle_generated::OPENAPI_PLUGIN)
        .and_then(|p| {
            super::gradle_generated::openapi(&script, p.version.as_deref(), &paths, &mut report)
        });
    let openapi_translated = openapi.is_some();
    let bridge = bridge(build_file, root, openapi, &paths);
    super::gradle_tasks::read(&script, bridge, &mut out, &mut report);
    let source_sets_read =
        super::gradle_generated::read_source_sets(&script, &paths, &mut out, &mut report);
    read_jacoco(&script, &plugins, &mut out, &mut report);
    let checkers = read_checkers(&script, &plugins, &mut vars, &mut out, &mut report);
    vars.report(&mut report);
    report_the_unreadable(
        &script,
        &settings,
        &plugins,
        &Understood {
            openapi: openapi_translated,
            source_sets: source_sets_read,
            checkers,
        },
        &out,
        &mut report,
    );

    Ok(Migration {
        source: Source::Gradle,
        source_file: build_file.to_path_buf(),
        manifest: out,
        report,
    })
}

/// `project.version`, when the script assigns one that has a value before
/// Gradle runs; `0.1.0`, reported, otherwise.
fn read_version(script: &str, vars: &Variables, report: &mut Report) -> String {
    match assignment_expression(script, "version").map(|e| vars.evaluate(&e)) {
        Some(Ok((v, _))) => {
            report.migrated(format!("project.version = {v}"));
            v
        }
        Some(Err(why)) => {
            // A version worked out when Gradle runs — from a property, a git
            // tag — has no value until then; the first string literal on the
            // line is more likely an argument than the version.
            report.review(format!(
                "project.version — {why}; defaulted to 0.1.0, set it in jrs.toml"
            ));
            "0.1.0".to_string()
        }
        None => {
            report.review(
                "project.version — no `version = ...` found; defaulted to 0.1.0".to_string(),
            );
            "0.1.0".to_string()
        }
    }
}

/// `group = ...`, which `jrs install` needs and nothing else does: a build
/// without one has nothing to report, and one worked out when Gradle runs is
/// left for the user to write down.
fn read_group(script: &str, vars: &Variables, report: &mut Report) -> Option<String> {
    match assignment_expression(script, "group").map(|e| vars.evaluate(&e)) {
        Some(Ok((group, _))) if manifest::check_project_group(&group, "project.group").is_ok() => {
            report.migrated(format!("project.group = {group}"));
            Some(group)
        }
        Some(Ok((group, _))) => {
            report.review(format!(
                "project.group — `{group}` is not a Maven group; set it in jrs.toml \
                 if the project is installed"
            ));
            None
        }
        Some(Err(why)) => {
            report.review(format!(
                "project.group — {why}; set it in jrs.toml if the project is installed"
            ));
            None
        }
        None => None,
    }
}

/// What the task pass needs from the rest: the plugin task translated, if
/// any, whether the wrapper is there, and the files that are build code.
fn bridge(
    build_file: &Path,
    root: &Path,
    openapi: Option<manifest::TaskDef>,
    paths: &super::gradle_generated::Paths,
) -> super::gradle_tasks::Bridge {
    super::gradle_tasks::Bridge {
        plugin_tasks: openapi
            .map(|def| {
                (
                    "openApiGenerate".to_string(),
                    "the OpenAPI Generator's CLI".to_string(),
                    def,
                )
            })
            .into_iter()
            .collect(),
        wrapper: root.join("gradlew").is_file(),
        paths: paths.clone(),
        build_files: [
            build_file
                .file_name()
                .map(|n| n.to_string_lossy().into_owned()),
            Some("settings.gradle".to_string()),
            Some("settings.gradle.kts".to_string()),
            Some("gradle.properties".to_string()),
        ]
        .into_iter()
        .flatten()
        .filter(|name| root.join(name).is_file())
        .fold(Vec::new(), |mut names, name| {
            if !names.contains(&name) {
                names.push(name);
            }
            names
        }),
    }
}

// ---- settings.gradle -------------------------------------------------------

#[derive(Debug, Default)]
struct Settings {
    root_project_name: Option<String>,
    includes: Vec<String>,
}

fn read_settings(root: &Path, report: &mut Report) -> Settings {
    let mut settings = Settings::default();
    for name in ["settings.gradle", "settings.gradle.kts"] {
        let path = root.join(name);
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let text = strip_comments(&text);
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("rootProject.name") {
                if let Some(value) = quoted(trimmed).first() {
                    settings.root_project_name = Some(value.clone());
                    report.migrated(format!("rootProject.name = {value} (from {name})"));
                }
            } else if trimmed.starts_with("include") {
                settings.includes.extend(quoted(trimmed));
            }
        }
        break;
    }
    settings
}

// ---- version catalog -------------------------------------------------------

/// `alias` → `group:artifact:version`, read from `gradle/libs.versions.toml`,
/// with its `[bundles]` and `[plugins]`.
#[derive(Debug, Default)]
struct Catalog {
    entries: BTreeMap<String, Dependency>,
    /// A bundle's name → the aliases of the libraries in it, in order.
    bundles: BTreeMap<String, Vec<String>>,
    /// A plugin's alias → its id, and its version when the catalog gives one.
    plugins: BTreeMap<String, (String, Option<String>)>,
}

/// Gradle's accessors replace `-`, `_` and `.` with `.`, so `libs.commons.lang3`
/// and the alias `commons-lang3` are the same thing.
fn catalog_lookup<'a, T>(map: &'a BTreeMap<String, T>, reference: &str) -> Option<&'a T> {
    let normalised = reference.replace(['-', '_', '.'], ".");
    map.iter()
        .find_map(|(alias, v)| (alias.replace(['-', '_', '.'], ".") == normalised).then_some(v))
}

impl Catalog {
    fn get(&self, reference: &str) -> Option<&Dependency> {
        catalog_lookup(&self.entries, reference)
    }

    /// `libs.bundles.<name>`'s libraries, or why it cannot be expanded.
    fn bundle(&self, name: &str) -> std::result::Result<Vec<Dependency>, String> {
        let aliases = catalog_lookup(&self.bundles, name)
            .ok_or_else(|| format!("no bundle `{name}` in the version catalog"))?;
        aliases
            .iter()
            .map(|alias| {
                self.get(alias).cloned().ok_or_else(|| {
                    format!("its alias `{alias}` is not a library the catalog versions")
                })
            })
            .collect()
    }

    /// `libs.plugins.<alias>`: the plugin's id and version.
    fn plugin(&self, reference: &str) -> Option<&(String, Option<String>)> {
        catalog_lookup(&self.plugins, reference)
    }
}

fn read_catalog(root: &Path, report: &mut Report) -> Catalog {
    let path = root.join("gradle").join("libs.versions.toml");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Catalog::default();
    };
    let Ok(table) = toml::from_str::<toml::Table>(&text) else {
        report.skipped("gradle/libs.versions.toml — could not be parsed".to_string());
        return Catalog::default();
    };

    let versions: BTreeMap<String, String> = table
        .get("versions")
        .and_then(|v| v.as_table())
        .map_or_default(|t| {
            t.iter()
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                .collect()
        });

    let mut entries = BTreeMap::new();
    let libraries = table.get("libraries").and_then(|v| v.as_table());
    for (alias, value) in libraries.into_iter().flatten() {
        let Some(entry) = value.as_table() else {
            // The compact `alias = "g:a:v"` form, or `"g:a"` for a library a
            // platform versions.
            if let Some(gav) = value.as_str()
                && let Some(dep) = parse_gav(gav).or_else(|| parse_ga(gav))
            {
                entries.insert(alias.clone(), dep);
            }
            continue;
        };

        let (group, artifact) = if let Some(module) = entry.get("module").and_then(|v| v.as_str()) {
            match module.split_once(':') {
                Some((g, a)) => (g.to_string(), a.to_string()),
                None => continue,
            }
        } else {
            let group = entry.get("group").and_then(|v| v.as_str());
            let name = entry.get("name").and_then(|v| v.as_str());
            match (group, name) {
                (Some(g), Some(a)) => (g.to_string(), a.to_string()),
                _ => continue,
            }
        };

        // No version at all is a library a platform versions; it is read as
        // one, and whether anything manages it is decided where it is used.
        if entry.get("version").is_none() && entry.get("version.ref").is_none() {
            entries.insert(alias.clone(), Dependency::new(group, artifact, ""));
            continue;
        }
        let Some(version) = catalog_version(entry, &versions) else {
            report.skipped(format!(
                "catalog alias `{alias}` — its version could not be resolved"
            ));
            continue;
        };
        entries.insert(alias.clone(), Dependency::new(group, artifact, version));
    }

    let bundles = read_catalog_bundles(&table, report);
    let plugins = read_catalog_plugins(&table, &versions);

    if !entries.is_empty() {
        report.migrated(format!(
            "gradle/libs.versions.toml — {} catalog entries read",
            entries.len()
        ));
    }
    Catalog {
        entries,
        bundles,
        plugins,
    }
}

/// A catalog entry's version: `version = "1.0"`, `version.ref = "x"`, or
/// `version = { ref = "x" }` / `{ require = "1.0" }`.
fn catalog_version(entry: &toml::Table, versions: &BTreeMap<String, String>) -> Option<String> {
    match entry.get("version") {
        Some(toml::Value::String(v)) => Some(v.clone()),
        Some(toml::Value::Table(t)) => t
            .get("ref")
            .and_then(|v| v.as_str())
            .and_then(|r| versions.get(r).cloned())
            .or_else(|| {
                t.get("require")
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
            }),
        _ => entry
            .get("version.ref")
            .and_then(|v| v.as_str())
            .and_then(|r| versions.get(r).cloned()),
    }
}

/// `[bundles]`: a name → the aliases of the libraries in it.
fn read_catalog_bundles(table: &toml::Table, report: &mut Report) -> BTreeMap<String, Vec<String>> {
    let mut bundles = BTreeMap::new();
    let bundle_table = table.get("bundles").and_then(|v| v.as_table());
    for (name, value) in bundle_table.into_iter().flatten() {
        let aliases: Option<Vec<String>> = value.as_array().map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        });
        match aliases {
            Some(aliases) => {
                bundles.insert(name.clone(), aliases);
            }
            None => report.skipped(format!("catalog bundle `{name}` — not a list of aliases")),
        }
    }
    bundles
}

/// `[plugins]`: `alias = "id:version"`, or a table with `id` and a
/// `version`, `version.ref` or `version = { ref = … }`.
fn read_catalog_plugins(
    table: &toml::Table,
    versions: &BTreeMap<String, String>,
) -> BTreeMap<String, (String, Option<String>)> {
    let mut plugins = BTreeMap::new();
    let plugin_table = table.get("plugins").and_then(|v| v.as_table());
    for (alias, value) in plugin_table.into_iter().flatten() {
        let plugin = match value {
            toml::Value::String(s) => s.split_once(':').map_or((s.clone(), None), |(id, v)| {
                (id.to_string(), Some(v.to_string()))
            }),
            toml::Value::Table(t) => {
                let Some(id) = t.get("id").and_then(|v| v.as_str()) else {
                    continue;
                };
                (id.to_string(), catalog_version(t, versions))
            }
            _ => continue,
        };
        plugins.insert(alias.clone(), plugin);
    }
    plugins
}

// ---- the build script ------------------------------------------------------

fn read_java(script: &str, out: &mut Manifest, report: &mut Report) {
    // A toolchain inside `kotlin { }` pins the JDK, not the release; that one
    // is `read_kotlin`'s.
    let kotlin = kotlin_lines(script);
    let toolchain = script
        .lines()
        .filter(|l| !kotlin.iter().any(|k| std::ptr::eq(k.as_ptr(), l.as_ptr())))
        .find(|l| l.contains("languageVersion") && l.contains("JavaLanguageVersion.of"))
        .and_then(|l| number_after(l, "JavaLanguageVersion.of"));

    let source = toolchain
        .or_else(|| assignment(script, "sourceCompatibility").and_then(|v| java_version(&v)));
    if let Some(source) = source {
        out.java.source = Some(source);
        report.migrated(format!("java.source = {source}"));
    }

    if let Some(target) = assignment(script, "targetCompatibility").and_then(|v| java_version(&v))
        && Some(target) != out.java.source
    {
        out.java.target = Some(target);
        report.migrated(format!("java.target = {target}"));
    }
}

fn read_main_class(script: &str, out: &mut Manifest, report: &mut Report) {
    for line in script.lines() {
        let trimmed = line.trim();
        let is_main = trimmed.starts_with("mainClass")
            || trimmed.starts_with("mainClassName")
            || trimmed.starts_with("getMainClass()");
        if !is_main {
            continue;
        }
        if let Some(value) = quoted(trimmed).first() {
            out.main_class = Some(value.clone());
            report.migrated(format!("project.main-class = {value}"));
            return;
        }
    }
}

fn read_dependencies(
    script: &str,
    catalog: &Catalog,
    vars: &mut Variables,
    out: &mut Manifest,
    report: &mut Report,
    projects: bool,
) {
    // The declaration whose `{ exclude ... }` closure is still open, and how
    // deep inside it the scan is.
    let mut closure: Option<(Target, usize, usize)> = None;
    let mut processors = Vec::new();
    let kotlin = out.language(Language::Kotlin).map(|c| c.version.clone());
    let managed = !out.managed.is_empty();
    // How deep inside `constraints { }` the scan is; `read_managed` read it.
    let mut constraints = 0usize;

    for line in block_lines(script, "dependencies") {
        let trimmed = line.trim();
        let (opens, closes) = (trimmed.matches('{').count(), trimmed.matches('}').count());
        if constraints > 0 {
            constraints = (constraints + opens).saturating_sub(closes);
            continue;
        }
        if trimmed.starts_with("constraints") && opens > closes {
            constraints = opens - closes;
            continue;
        }
        if let Some((target, index, depth)) = &mut closure {
            if let Some(exclusion) = parse_exclude(trimmed) {
                table(out, *target)[*index].exclusions.push(exclusion);
            }
            *depth = (*depth + opens).saturating_sub(closes);
            if *depth == 0 {
                closure = None;
            }
            continue;
        }

        let Some(config) = leading_word(trimmed) else {
            continue;
        };
        let Some(target) = config_target(&config) else {
            if REPORTED_CONFIGS.contains(&config.as_str()) {
                report.skipped(format!(
                    "`{trimmed}` — the `{config}` configuration has no equivalent in jrs.toml"
                ));
            }
            continue;
        };

        // Everything up to a trailing closure is the declaration itself; the
        // braces of `"g:a:${v}"` open none.
        let (declaration, inline_closure) = match braces(trimmed).first {
            Some(at) => (&trimmed[..at], Some(&trimmed[at..])),
            None => (trimmed, None),
        };
        // `platform(...)` is a BOM, which `read_managed` put in [managed].
        if platform_argument(declaration).is_some() {
            continue;
        }
        // `project(":core")` in a multi-project build: another member.
        if projects && push_project(out, target, declaration) {
            continue;
        }
        // `files(...)` and `fileTree(...)`: jars in the project, not coordinates.
        if let Some(jars) = super::gradle_files::read(trimmed, &out.root, report) {
            for dep in jars {
                push_local(out, target, dep, report, config.as_str());
            }
            continue;
        }
        // `libs.bundles.<name>`: every library in the bundle, one by one.
        if push_bundle(declaration, &config, target, managed, catalog, out, report) {
            continue;
        }
        let Some(mut dep) = read_declaration(
            declaration,
            &config,
            kotlin.as_deref(),
            managed,
            catalog,
            vars,
            report,
        ) else {
            continue;
        };
        if let Some(body) = inline_closure {
            dep.exclusions.extend(parse_exclude(body));
        }
        if target == Target::Processor {
            processors.push(dep.key());
        }
        let index = push(out, target, dep, report, config.as_str());
        if opens > closes {
            closure = Some((target, index, opens - closes));
        }
    }

    if !processors.is_empty() {
        let has_flag = out.java.javac_args.iter().any(|a| a.starts_with("-proc:"));
        let added = out.java.source.is_some_and(|s| s >= 21) && !has_flag;
        if added {
            out.java.javac_args.push("-proc:full".to_string());
        }
        report.review(format!(
            "annotation processors {} — put on the compile classpath as compile-only \
             dependencies; javac from JDK 23 on runs them only with `-proc:full` in \
             java.javac-args{}",
            processors.join(", "),
            if added {
                ", which was added"
            } else {
                ", which JDK 17 does not accept, so it was not added"
            }
        ));
    }
}

/// A `project(":core")` declaration as a module dependency, which the
/// workspace's translation points at the member's directory. Whether it
/// was one.
fn push_project(out: &mut Manifest, target: Target, declaration: &str) -> bool {
    let Some(path) = project_reference(declaration) else {
        return false;
    };
    out.modules.push(manifest::ModuleDependency {
        name: String::new(),
        path,
        dev: target == Target::Test,
        compile_only: matches!(target, Target::CompileOnly | Target::Processor),
        runtime_only: target == Target::RuntimeOnly,
    });
    true
}

/// The project a `project(":core")` (or `projects.core`) declaration names:
/// its Gradle path, or the type-safe accessor as written after `projects.`.
fn project_reference(declaration: &str) -> Option<String> {
    if let Some(at) = declaration.find("project(") {
        let path = quoted(&declaration[at..]).into_iter().next()?;
        return path.starts_with(':').then_some(path);
    }
    let at = declaration.find("projects.")?;
    let accessor: String = declaration[at + "projects.".len()..]
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '.' || *c == '_')
        .collect();
    (!accessor.is_empty()).then(|| format!("projects.{accessor}"))
}

/// The bodies of a root script's `subprojects { }` and `allprojects { }`
/// blocks: what Gradle configures every subproject with.
pub(super) fn shared_configuration(script: &str) -> String {
    let script = strip_comments(script);
    let mut lines = block_lines(&script, "allprojects");
    lines.extend(block_lines(&script, "subprojects"));
    lines.join("\n")
}

/// The projects `settings.gradle(.kts)` in `root` includes, by Gradle path
/// (`:core`, `:libs:util`), and `rootProject.name` when it has one.
pub(super) fn settings_projects(root: &Path) -> (Vec<String>, Option<String>) {
    let settings = read_settings(root, &mut Report::default());
    let mut paths = Vec::new();
    for include in settings.includes {
        let path = if include.starts_with(':') {
            include
        } else {
            format!(":{include}")
        };
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    (paths, settings.root_project_name)
}

/// The version catalog's libraries with a version, as
/// (group, artifact, version), for a workspace's root `[managed]`.
pub(super) fn catalog_versions(root: &Path) -> Vec<(String, String, String)> {
    read_catalog(root, &mut Report::default())
        .entries
        .values()
        .filter(|d| !d.is_managed() && d.classifier.is_none())
        .map(|d| (d.group.clone(), d.artifact.clone(), d.version.clone()))
        .collect()
}

/// Where a dependency declared in Gradle's `config` goes in `jrs.toml`.
fn config_target(config: &str) -> Option<Target> {
    if MAIN_CONFIGS.contains(&config) {
        Some(Target::Main)
    } else if COMPILE_ONLY_CONFIGS.contains(&config) {
        Some(Target::CompileOnly)
    } else if RUNTIME_ONLY_CONFIGS.contains(&config) {
        Some(Target::RuntimeOnly)
    } else if PROCESSOR_CONFIGS.contains(&config) {
        Some(Target::Processor)
    } else if TEST_CONFIGS.contains(&config) {
        Some(Target::Test)
    } else {
        None
    }
}

/// `libs.bundles.<name>` in `declaration`: push every library in the bundle,
/// and say whether it was one.
fn push_bundle(
    declaration: &str,
    config: &str,
    target: Target,
    managed: bool,
    catalog: &Catalog,
    out: &mut Manifest,
    report: &mut Report,
) -> bool {
    let Some(bundle) = catalog_reference(declaration)
        .as_deref()
        .and_then(|r| r.strip_prefix("bundles."))
        .map(str::to_string)
    else {
        return false;
    };
    match catalog.bundle(&bundle) {
        Ok(deps) => {
            report.migrated(format!(
                "`{config} libs.bundles.{bundle}` — {} libraries from the catalog's \
                 bundle",
                deps.len()
            ));
            for dep in deps {
                if dep.is_managed() && !managed {
                    report.skipped(format!(
                        "`{}` in bundle `{bundle}` — it has no version, and nothing \
                         in the build manages one",
                        dep.key()
                    ));
                    continue;
                }
                push(out, target, dep, report, config);
            }
        }
        Err(why) => report.skipped(format!(
            "`{config} libs.bundles.{bundle}` — {why}; add its libraries to jrs.toml \
             by hand"
        )),
    }
    true
}

/// One dependency declaration, without its closure: a catalog reference, a
/// `g:a:v` literal, the map notation, or `kotlin("<module>")` at `kotlin`,
/// the `[kotlin]` version. A coordinate without a version is migrated as one
/// when something `[managed]` holds (`managed`) can version it. A version
/// from a variable is read through `vars`; one that cannot be read leaves
/// the declaration out.
fn read_declaration(
    text: &str,
    config: &str,
    kotlin: Option<&str>,
    managed: bool,
    catalog: &Catalog,
    vars: &mut Variables,
    report: &mut Report,
) -> Option<Dependency> {
    if let Some((module, version)) = kotlin_notation(text) {
        return kotlin_dependency(text.trim(), &module, version.as_deref().or(kotlin), report);
    }
    let trimmed = text.trim();
    let unversioned = |mut dep: Dependency, report: &mut Report| {
        // The Kotlin Gradle plugin gives its own libraries its version, before
        // any BOM is asked: Spring Boot's would pick another kotlin-reflect.
        if let Some(version) = kotlin
            && dep.group == "org.jetbrains.kotlin"
            && dep.artifact.starts_with("kotlin-")
        {
            version.clone_into(&mut dep.version);
            report.migrated(format!(
                "`{trimmed}` — {} at [kotlin]'s version, {version}, which the Kotlin \
                 plugin gives its libraries that name none",
                dep.key()
            ));
            return Some(dep);
        }
        if managed {
            return Some(dep);
        }
        report.skipped(format!(
            "`{trimmed}` — {} has no version, and nothing in the build manages one",
            dep.key()
        ));
        None
    };

    // `libs.foo.bar`, resolved through the version catalog.
    if let Some(reference) = catalog_reference(text) {
        let found = catalog.get(&reference).cloned();
        return match found {
            Some(dep) if dep.is_managed() => unversioned(dep, report),
            Some(dep) => Some(dep),
            None => {
                report.skipped(format!(
                    "`{config} libs.{reference}` — no such alias in the version \
                     catalog; add it to jrs.toml by hand"
                ));
                None
            }
        };
    }

    let unread = |why: Unread, report: &mut Report| {
        report.skipped(format!(
            "`{trimmed}` — {why}; jrs writes no dependency without its version, so add \
             it to jrs.toml by hand"
        ));
        None
    };

    // `implementation 'g:a:v'` / `implementation("g:a:v")`, `"g:a:$v"`, or `'g:a'`
    match literal_gav(text, vars) {
        Ok(Some((dep, names))) => {
            vars.used_by_dependency(&names);
            return Some(dep);
        }
        Ok(None) => {}
        Err(why) => return unread(why, report),
    }
    let literals = quoted(text);
    if let Some(dep) = literals.first().and_then(|s| parse_ga(s)) {
        return unversioned(dep, report);
    }

    // `implementation group: 'g', name: 'a', version: 'v'`
    match parse_map_notation(text, vars) {
        Some(Ok((dep, _))) if dep.is_managed() => return unversioned(dep, report),
        Some(Ok((dep, names))) => {
            vars.used_by_dependency(&names);
            return Some(dep);
        }
        Some(Err(why)) => return unread(why, report),
        None => {}
    }

    if literals.len() == 1 {
        let literal = &literals[0];
        let why = if literal.contains('$') {
            "interpolated from a variable, which jrs cannot evaluate \
             without running Gradle"
        } else {
            "not a group:artifact:version coordinate"
        };
        report.skipped(format!("`{trimmed}` — `{literal}` is {why}"));
    } else {
        report.skipped(format!(
            "`{trimmed}` — built from a variable or an expression, which jrs \
             cannot evaluate without running Gradle"
        ));
    }
    None
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
    Main,
    CompileOnly,
    RuntimeOnly,
    Processor,
    Test,
}

fn table(out: &mut Manifest, target: Target) -> &mut Vec<Dependency> {
    match target {
        Target::Test => &mut out.dev_dependencies,
        _ => &mut out.dependencies,
    }
}

/// Add a dependency, returning its index in its table.
///
/// `compileOnly` and `annotationProcessor` naming the same library is the usual
/// Lombok setup, and becomes one compile-only entry; a plain `implementation`
/// of it wins over both. `compileOnly` and `runtimeOnly` of one library add up
/// to a plain entry.
fn push(
    out: &mut Manifest,
    target: Target,
    mut dep: Dependency,
    report: &mut Report,
    config: &str,
) -> usize {
    dep.compile_only = matches!(target, Target::CompileOnly | Target::Processor);
    dep.runtime_only = target == Target::RuntimeOnly;
    let entries = table(out, target);
    if let Some(index) = entries.iter().position(|d| d.key() == dep.key()) {
        let existing = &mut entries[index];
        let widened = target == Target::Main
            || (existing.compile_only && dep.runtime_only)
            || (existing.runtime_only && dep.compile_only);
        if widened {
            existing.compile_only = false;
            existing.runtime_only = false;
        }
        report.migrated(format!(
            "{} ({config}, merged with an earlier declaration)",
            dep.key()
        ));
        return index;
    }
    report.migrated(format!("{} ({config})", dep.key()));
    entries.push(dep);
    entries.len() - 1
}

/// Add a local jar. Two jars with one file name in different directories get
/// distinct keys, `-2` and on after the first.
fn push_local(
    out: &mut Manifest,
    target: Target,
    mut dep: Dependency,
    report: &mut Report,
    config: &str,
) {
    let base = dep.artifact.clone();
    let mut n = 2;
    while table(out, target)
        .iter()
        .any(|d| d.key() == dep.key() && d.path != dep.path)
    {
        dep.artifact = format!("{base}-{n}");
        n += 1;
    }
    push(out, target, dep, report, config);
}

/// `exclude group: 'x', module: 'y'`, `exclude(group = "x")`, or
/// `transitive = false`, which excludes everything.
fn parse_exclude(text: &str) -> Option<Exclusion> {
    let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.contains("transitive=false") || compact.contains("isTransitive=false") {
        return Some(Exclusion {
            group: "*".into(),
            artifact: "*".into(),
        });
    }
    let at = text.find("exclude")?;
    let rest = &text[at + "exclude".len()..];
    let field = |key: &str| -> Option<String> {
        let at = rest.find(key)?;
        let after = rest[at + key.len()..].trim_start();
        after
            .starts_with([':', '='])
            .then(|| quoted(after).into_iter().next())
            .flatten()
    };
    let group = field("group");
    let module = field("module");
    if group.is_none() && module.is_none() {
        return None;
    }
    Some(Exclusion {
        group: group.unwrap_or_else(|| "*".into()),
        artifact: module.unwrap_or_else(|| "*".into()),
    })
}

/// One statement in `constraints { }`. A constraint versions the artifact
/// wherever it turns up, which is what a `[managed]` version does; only a
/// literal `g:a:v`, perhaps from a variable, with no closure (`plain`) is one
/// jrs can read.
fn constraint(
    statement: &str,
    plain: bool,
    vars: &mut Variables,
    out: &mut Manifest,
    report: &mut Report,
    pinned: &mut usize,
) {
    if !leading_word(statement).is_some_and(|w| is_configuration(&w)) {
        return;
    }
    match literal_gav(statement, vars) {
        Ok(Some((d, names))) if plain => {
            vars.used_by_dependency(&names);
            if super::add_managed(out, &d.group, &d.artifact, &d.version) {
                *pinned += 1;
            }
        }
        Err(why) => report.skipped(format!(
            "`{statement}` — {why}; pin it in [managed] by hand"
        )),
        _ => report.skipped(format!(
            "`{statement}` — a constraint jrs cannot read: only a literal \
             group:artifact:version is; pin it in [managed] by hand"
        )),
    }
}

/// What follows `platform(` or `enforcedPlatform(` in a declaration: the
/// BOM it names, and whatever comes after.
fn platform_argument(text: &str) -> Option<&str> {
    ["enforcedPlatform(", "platform("]
        .iter()
        .find_map(|call| text.find(call).map(|at| &text[at + call.len()..]))
}

/// Whether `word` is a configuration a dependency is declared in.
fn is_configuration(word: &str) -> bool {
    [
        MAIN_CONFIGS,
        COMPILE_ONLY_CONFIGS,
        RUNTIME_ONLY_CONFIGS,
        PROCESSOR_CONFIGS,
        TEST_CONFIGS,
    ]
    .iter()
    .any(|configs| configs.contains(&word))
}

/// What versions the dependencies the build leaves unversioned, into
/// `[managed]` (SPEC §8.9): Spring Boot's plugins, which import Boot's BOM;
/// the dependency-management plugin's `dependencyManagement { }` block, with
/// its `mavenBom` imports and `dependency` pins; and `platform()` and
/// `constraints { }` in `dependencies { }`.
fn read_managed(
    script: &str,
    plugins: &[Plugin],
    catalog: &Catalog,
    vars: &mut Variables,
    out: &mut Manifest,
    report: &mut Report,
) {
    let boot = plugins.iter().find(|p| p.id == "org.springframework.boot");
    let boot_version = boot.and_then(|p| p.version.clone());
    if let Some(boot) = boot {
        let from = "plugin `org.springframework.boot`";
        let dependency_management = plugins
            .iter()
            .any(|p| p.id == "io.spring.dependency-management");
        match &boot.version {
            // Without the dependency-management plugin, Boot's BOM comes in
            // only through `platform(SpringBootPlugin.BOM_COORDINATES)`,
            // which is read below.
            Some(version) if dependency_management => super::spring_boot_bom(
                out,
                version,
                "plugins `org.springframework.boot` and `io.spring.dependency-management`",
                report,
            ),
            Some(_) => {}
            None => report.skipped(format!(
                "{from} — {}, so Spring Boot's BOM was not added to [managed]",
                unread_version(boot)
            )),
        }
        super::spring_boot_parameters(out, from, report);
        super::spring_boot_application(out, from, report);
    }

    read_ktor(plugins, out, report);

    let mut pinned = read_dependency_management(script, vars, out, report);

    let mut constraints = 0usize;
    for line in block_lines(script, "dependencies") {
        let trimmed = line.trim();
        let (opens, closes) = (trimmed.matches('{').count(), trimmed.matches('}').count());
        if constraints > 0 {
            constraints = (constraints + opens).saturating_sub(closes);
            let plain = braces(trimmed).first.is_none();
            constraint(trimmed, plain, vars, out, report, &mut pinned);
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("constraints")
            && rest.trim_start().starts_with('{')
        {
            // `constraints { implementation 'g:a:v' }` on one line.
            for statement in gradle_vars::statements(rest) {
                constraint(&statement, true, vars, out, report, &mut pinned);
            }
            constraints = opens.saturating_sub(closes);
            continue;
        }
        let Some(argument) = platform_argument(trimmed) else {
            continue;
        };
        let bom = if argument
            .trim_start()
            .starts_with("SpringBootPlugin.BOM_COORDINATES")
        {
            boot_version
                .as_ref()
                .map(|v| Dependency::new(super::SPRING_BOOT_GROUP, "spring-boot-dependencies", v))
        } else if let Some(reference) = catalog_reference(argument) {
            catalog.get(&reference).filter(|d| !d.is_managed()).cloned()
        } else {
            match literal_gav(argument, vars) {
                Ok(found) => found.map(|(bom, names)| {
                    vars.used_by_dependency(&names);
                    bom
                }),
                Err(why) => {
                    report.skipped(format!(
                        "`{trimmed}` — {why}; add the platform to [managed] as a BOM by hand"
                    ));
                    continue;
                }
            }
        };
        let Some(bom) = bom else {
            report.skipped(format!(
                "`{trimmed}` — the platform is not a group:artifact:version jrs can read; \
                 add it to [managed] as a BOM by hand"
            ));
            continue;
        };
        super::add_bom(
            out,
            &bom.group,
            &bom.artifact,
            &bom.version,
            &format!("`{trimmed}`"),
            report,
        );
        if trimmed.contains("enforcedPlatform(") {
            report.review(format!(
                "`{trimmed}` — [managed] holds the whole graph to the BOM's versions, as \
                 enforcedPlatform does, but a version written in [dependencies] still wins"
            ));
        }
    }
    read_forced(script, catalog, vars, out, report, &mut pinned);
    if pinned > 0 {
        let s = if pinned == 1 { "" } else { "s" };
        report.migrated(format!(
            "[managed] — {pinned} version{s} from the build's dependency management and \
             constraints"
        ));
    }
}

/// The Ktor plugin adds `platform("io.ktor:ktor-bom:<its version>")` to
/// `implementation` once a Kotlin plugin is applied, which the test
/// configurations extend; `[managed]` covers both. Its other work — the fat
/// jar, Docker images — is reported for review.
fn read_ktor(plugins: &[Plugin], out: &mut Manifest, report: &mut Report) {
    let Some(ktor) = plugins.iter().find(|p| p.id == KTOR_PLUGIN) else {
        return;
    };
    let from = format!("plugin `{KTOR_PLUGIN}`");
    match &ktor.version {
        Some(version) => super::add_bom(out, "io.ktor", "ktor-bom", version, &from, report),
        None => report.skipped(format!(
            "{from} — {}, so Ktor's BOM was not added to [managed]",
            unread_version(ktor)
        )),
    }
    report.review(format!(
        "{from} — its tasks are not migrated: `jrs package --fat` builds the fat jar \
         `buildFatJar` does, and its Docker images have no counterpart"
    ));
}

/// The Ktor Gradle plugin's id.
const KTOR_PLUGIN: &str = "io.ktor.plugin";

/// `resolutionStrategy { force(...) }`, in `configurations.all { }` or one
/// configuration's block: a version the whole graph is held to, which is what
/// `[managed]` does. Each argument is a catalog reference or a literal
/// `group:artifact:version`.
fn read_forced(
    script: &str,
    catalog: &Catalog,
    vars: &mut Variables,
    out: &mut Manifest,
    report: &mut Report,
    pinned: &mut usize,
) {
    for line in blocks_where(script, |header| header.starts_with("resolutionStrategy")) {
        let trimmed = line.trim();
        let Some(args) = trimmed
            .strip_prefix("force")
            .map(str::trim_start)
            .and_then(|r| r.strip_prefix('('))
            .and_then(|r| r.trim_end().strip_suffix(')'))
        else {
            continue;
        };
        for arg in split_top_level(args) {
            let arg = arg.trim();
            let forced = if let Some(reference) = catalog_reference(arg) {
                catalog
                    .get(&reference)
                    .filter(|d| !d.is_managed())
                    .cloned()
                    .ok_or_else(|| format!("`libs.{reference}` is no versioned catalog library"))
            } else {
                match literal_gav(arg, vars) {
                    Ok(Some((dep, names))) => {
                        vars.used_by_dependency(&names);
                        Ok(dep)
                    }
                    Ok(None) => Err("it is not a group:artifact:version".to_string()),
                    Err(why) => Err(why),
                }
            };
            match forced {
                Ok(dep) => {
                    if super::add_managed(out, &dep.group, &dep.artifact, &dep.version) {
                        *pinned += 1;
                        report.migrated(format!(
                            "`force({arg})` → [managed] {}:{} = {}",
                            dep.group, dep.artifact, dep.version
                        ));
                    }
                }
                Err(why) => {
                    report.skipped(format!("`{trimmed}` — {why}; pin it in [managed] by hand"));
                }
            }
        }
    }
}

/// The dependency-management plugin's `dependencyManagement { }` block: its
/// `mavenBom` imports and `dependency` pins. Returns how many versions it
/// pinned.
fn read_dependency_management(
    script: &str,
    vars: &mut Variables,
    out: &mut Manifest,
    report: &mut Report,
) -> usize {
    let mut pinned = 0;
    for line in block_lines(script, "dependencyManagement") {
        // `imports { mavenBom '...' }` is as often written on one line as on
        // three, so each statement between braces is read on its own.
        for statement in gradle_vars::statements(line) {
            let statement = statement.as_str();
            let Some(word) = leading_word(statement) else {
                continue;
            };
            if !matches!(word.as_str(), "mavenBom" | "dependency" | "dependencySet") {
                continue;
            }
            let literal = match literal_gav(statement, vars) {
                Ok(literal) => literal,
                Err(why) => {
                    report.skipped(format!(
                        "`{statement}` — {why}; add it to [managed] by hand"
                    ));
                    continue;
                }
            };
            match (word.as_str(), literal) {
                ("mavenBom", Some((bom, names))) => {
                    vars.used_by_dependency(&names);
                    super::add_bom(
                        out,
                        &bom.group,
                        &bom.artifact,
                        &bom.version,
                        &format!("`{statement}`"),
                        report,
                    );
                }
                ("dependency", Some((d, names))) => {
                    vars.used_by_dependency(&names);
                    if super::add_managed(out, &d.group, &d.artifact, &d.version) {
                        pinned += 1;
                    }
                }
                ("mavenBom" | "dependency", None) => report.skipped(format!(
                    "`{statement}` — not a literal group:artifact:version, which jrs can \
                     read without running Gradle; add it to [managed] by hand"
                )),
                ("dependencySet", _) => report.skipped(format!(
                    "`{statement}` — dependency sets are not read; pin each version in \
                     [managed]"
                )),
                _ => {}
            }
        }
    }
    pinned
}

/// `applicationDefaultJvmArgs` for `jrs run`; the test task's `jvmArgs` and
/// `systemProperty` for `jrs test`.
fn read_jvm_args(script: &str, vars: &mut Variables, out: &mut Manifest, report: &mut Report) {
    if let Some(line) = script
        .lines()
        .find(|l| l.trim().starts_with("applicationDefaultJvmArgs"))
    {
        let mut args = jvm_arguments(line.trim(), vars, report);
        for agent in take_java_agents(&mut args) {
            translate_java_agent("run", &agent, out, report);
        }
        if !args.is_empty() {
            report.migrated(format!("run.jvm-args = {args:?}"));
            out.run.jvm_args = args;
        }
    }

    // `tasks.withType(JavaExec)` and `bootRun { }` start the program as
    // `jrs run` does.
    let mut run_args = Vec::new();
    for line in blocks_where(script, is_run_block) {
        let trimmed = line.trim();
        if trimmed.starts_with("jvmArgs") {
            run_args.extend(jvm_arguments(trimmed, vars, report));
        }
    }
    let run_agents = take_java_agents(&mut run_args);
    let mut fresh: Vec<String> = Vec::new();
    for arg in run_args {
        if !out.run.jvm_args.contains(&arg) && !fresh.contains(&arg) {
            fresh.push(arg);
        }
    }
    let run_args = fresh;
    if !run_args.is_empty() {
        report.migrated(format!("run.jvm-args += {run_args:?}"));
        out.run.jvm_args.extend(run_args);
    }
    for agent in run_agents {
        translate_java_agent("run", &agent, out, report);
    }

    // `options.compilerArgs` in `compileJava { }` or
    // `tasks.withType(JavaCompile)`: javac's own flags.
    let mut javac_args = Vec::new();
    for line in blocks_where(script, is_compile_block) {
        let trimmed = line.trim();
        if trimmed.contains("compilerArgs") {
            let args = quoted(trimmed);
            if args.is_empty() {
                report.skipped(format!("`{trimmed}` — its value is computed"));
            }
            javac_args.extend(args);
        }
    }
    for arg in javac_args {
        if !out.java.javac_args.contains(&arg) {
            report.migrated(format!(
                "java.javac-args += {arg} (from `options.compilerArgs`)"
            ));
            out.java.javac_args.push(arg);
        }
    }

    let mut test_args = Vec::new();
    let mut test_agents = Vec::new();
    for line in blocks_where(script, is_test_block) {
        let trimmed = line.trim();
        if trimmed.starts_with("jvmArgs") {
            let mut args = jvm_arguments(trimmed, vars, report);
            test_agents.extend(take_java_agents(&mut args));
            test_args.extend(args);
        } else if trimmed.starts_with("systemProperty") && !trimmed.starts_with("systemProperties")
        {
            if let [key, value] = jvm_arguments(trimmed, vars, report).as_slice() {
                test_args.push(format!("-D{key}={value}"));
            }
        } else if trimmed.contains("useTestNG") {
            report.skipped(
                "`useTestNG()` — jrs runs JUnit 5, and JUnit 4 through the Vintage \
                 engine; TestNG is not supported"
                    .to_string(),
            );
        } else if let Some(value) = setting(trimmed, "maxParallelForks") {
            read_max_parallel_forks(trimmed, value, out, report);
        } else if setting(trimmed, "forkEvery").is_some() {
            report.skipped(format!(
                "`{trimmed}` — Gradle restarts a test JVM after so many classes; jrs starts \
                 each test JVM once, for its whole share of the classes"
            ));
        }
    }
    if !test_args.is_empty() {
        report.migrated(format!("test.jvm-args = {test_args:?}"));
        out.test.jvm_args = test_args;
    }
    for agent in test_agents {
        translate_java_agent("test", &agent, out, report);
    }
}

/// The string literals on a line of JVM arguments, each `$name` or `${…}` in
/// a double-quoted one replaced by the variable's value. One that names a
/// variable jrs cannot read is left out and reported, never copied as text:
/// the JVM would get the template itself. A `-javaagent:` is kept whole for
/// [`translate_java_agent`], which never copies its path.
fn jvm_arguments(line: &str, vars: &mut Variables, report: &mut Report) -> Vec<String> {
    let mut args = Vec::new();
    for (quote, text) in gradle_vars::literals(line) {
        if quote != '"' || !text.contains('$') || text.starts_with("-javaagent:") {
            args.push(text);
            continue;
        }
        match vars.interpolate(&text) {
            Ok((arg, names)) => {
                vars.used_by_argument(&names);
                args.push(arg);
            }
            Err(why) => report.skipped(format!(
                "\"{text}\" in `{line}` — {why}; the argument was left out, add it to \
                 jvm-args by hand"
            )),
        }
    }
    args
}

/// The value of `key = value` or `key value` on one line of a Gradle block, in
/// either DSL; `None` when the line sets something else.
fn setting<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let rest = line.strip_prefix(key)?;
    let value = match rest.trim_start().strip_prefix('=') {
        Some(value) => value,
        None if rest.starts_with(char::is_whitespace) => rest,
        None => return None,
    };
    Some(value.trim().trim_end_matches(';').trim_end())
}

/// `maxParallelForks` → `test.forks`. Builds usually compute it from the
/// machine's cores, which a committed jrs.toml cannot, so that is reported.
fn read_max_parallel_forks(line: &str, value: &str, out: &mut Manifest, report: &mut Report) {
    match value.parse::<u32>() {
        Ok(0) => {}
        // Gradle's default, but not jrs's, which splits a large suite.
        Ok(n) => {
            out.test.forks = n;
            report.migrated(format!("test.forks = {n} (from maxParallelForks)"));
        }
        Err(_) => report.skipped(format!(
            "`{line}` — its value is computed; set test.forks to a number of test JVMs"
        )),
    }
}

/// The `-javaagent:` arguments out of `args`, in order.
fn take_java_agents(args: &mut Vec<String>) -> Vec<String> {
    let (agents, rest) = std::mem::take(args)
        .into_iter()
        .partition(|a| a.starts_with("-javaagent:"));
    *args = rest;
    agents
}

/// A `-javaagent:` argument names its jar by path, and in a Gradle build that
/// path is into Gradle's own cache, which a committed jrs.toml cannot name.
/// Mockito's documented recipe is the one jrs can translate: its agent is the
/// `mockito-core` jar the project already depends on, so `java-agents` names
/// that. Any other agent is reported.
fn translate_java_agent(section: &str, arg: &str, out: &mut Manifest, report: &mut Report) {
    let is_mockito = |d: &Dependency| d.group == "org.mockito" && d.artifact == "mockito-core";
    let declared = if section == "run" {
        out.dependencies.iter().any(is_mockito)
    } else {
        out.dependencies
            .iter()
            .chain(&out.dev_dependencies)
            .any(is_mockito)
    };
    if !(declared && arg.to_ascii_lowercase().contains("mockito")) {
        report.skipped(format!(
            "`{arg}` in the {section} JVM's arguments — a path jrs cannot carry over; name \
             the agent in `{section}.java-agents` by `group:artifact:version`, and jrs pins \
             its jar"
        ));
        return;
    }
    let mockito = crate::manifest::JavaAgent::Graph(Ga::new("org.mockito", "mockito-core"));
    let agents = if section == "run" {
        &mut out.run.java_agents
    } else {
        &mut out.test.java_agents
    };
    if !agents.contains(&mockito) {
        agents.push(mockito);
    }
    report.migrated(format!(
        "{section}.java-agents = [\"org.mockito:mockito-core\"] (from `{arg}`)"
    ));
}

/// `compileJava { }`, and the `tasks.compileJava` / `tasks.withType(JavaCompile)`
/// spellings of it.
fn is_compile_block(header: &str) -> bool {
    let compact: String = header.chars().filter(|c| !c.is_whitespace()).collect();
    [
        "compileJava{",
        "tasks.compileJava{",
        "tasks.named('compileJava')",
        "tasks.named(\"compileJava\")",
        "tasks.named<JavaCompile>(\"compileJava\")",
        "tasks.withType(JavaCompile)",
        "tasks.withType<JavaCompile>",
    ]
    .iter()
    .any(|h| compact.starts_with(h))
}

/// `bootRun { }`, the `application` plugin's `run { }`, and
/// `tasks.withType(JavaExec)` — what starts the program.
fn is_run_block(header: &str) -> bool {
    let compact: String = header.chars().filter(|c| !c.is_whitespace()).collect();
    [
        "bootRun{",
        "run{",
        "tasks.bootRun{",
        "tasks.run{",
        "tasks.named('bootRun')",
        "tasks.named(\"bootRun\")",
        "tasks.named<BootRun>(\"bootRun\")",
        "tasks.named<JavaExec>(\"run\")",
        "tasks.withType(JavaExec)",
        "tasks.withType<JavaExec>",
    ]
    .iter()
    .any(|h| compact.starts_with(h))
}

/// `test { }`, and the `tasks.test` / `tasks.withType(Test)` spellings of it.
fn is_test_block(header: &str) -> bool {
    let compact: String = header.chars().filter(|c| !c.is_whitespace()).collect();
    compact.starts_with("test{")
        || compact.starts_with("tasks.test")
        || compact.starts_with("tasks.withType(Test")
        || compact.starts_with("tasks.withType<Test>")
        || compact.starts_with("tasks.named<Test>")
        || compact.starts_with("tasks.named('test'")
        || compact.starts_with("tasks.named(\"test\"")
}

/// `jar { manifest { attributes(...) } }`, in either DSL, → `[package.manifest]`.
///
/// Literal values are carried over; `version` and `project.version` become
/// `{project.version}`, and `project.name` and `rootProject.name` become
/// `{project.name}`. Any other expression is reported, not guessed at. A
/// `Main-Class` attribute sets `project.main-class` when nothing else did;
/// the other attributes jrs writes itself are reported. `withSourcesJar()`
/// and `withJavadocJar()` have no manifest key — they are `jrs package`
/// flags — so they are reported with the flag to use.
fn read_jar_manifest(script: &str, out: &mut Manifest, report: &mut Report) {
    let mut text = blocks_where(script, is_jar_block).join("\n");
    for line in script.lines() {
        if line.trim().starts_with("jar.manifest") {
            text.push('\n');
            text.push_str(line);
        }
    }
    for (name, expression) in jar_attribute_pairs(&text) {
        let Some(raw) = attribute_value(&expression) else {
            report.skipped(format!(
                "jar manifest attribute `{name}` — its value is computed (`{expression}`)"
            ));
            continue;
        };
        if name.eq_ignore_ascii_case("Main-Class") {
            match &out.main_class {
                None if !raw.contains('{') => {
                    report.migrated(format!(
                        "project.main-class = {raw} (from the jar manifest)"
                    ));
                    out.main_class = Some(raw);
                }
                Some(main) if *main == raw => {}
                _ => report.skipped(format!(
                    "jar manifest attribute `Main-Class: {raw}` — the main class is \
                     `project.main-class`"
                )),
            }
            continue;
        }
        if out
            .package
            .manifest
            .iter()
            .any(|(n, _)| n.eq_ignore_ascii_case(&name))
        {
            report.skipped(format!(
                "jar manifest attribute `{name}` — set more than once; the first is kept"
            ));
            continue;
        }
        match manifest::jar_attribute(&name, &raw) {
            Ok(template) => {
                report.migrated(format!("package.manifest.{name} = {raw}"));
                out.package.manifest.push((name, template));
            }
            Err(e) => report.skipped(format!("jar manifest attribute — {e}")),
        }
    }

    for (call, flag) in [
        ("withSourcesJar", "--sources"),
        ("withJavadocJar", "--javadoc"),
    ] {
        if script.contains(call) {
            report.skipped(format!(
                "`{call}()` — a flag in jrs, not a manifest key: `jrs package {flag}`"
            ));
        }
    }
}

/// `processResources { filesMatching(...) { expand(...) } }`, in either DSL,
/// → `[resources]`.
///
/// `filesMatching` patterns become `resources.expand` as written, and an
/// `expand` outside one expands every file, `**`. `expand(project.properties)`
/// gives the properties such a resource is likely to name — `version`,
/// `name`, and `group` and `description` when the build sets them literally;
/// a map gives its own entries, `version` / `project.version` as
/// `{project.version}`. `filter`, `from` and the rest of `ProcessResources`
/// are reported: jrs copies the resource tree as it is.
fn read_resources(script: &str, vars: &Variables, out: &mut Manifest, report: &mut Report) {
    let lines = blocks_where(script, is_process_resources_block);
    if lines.is_empty() {
        return;
    }
    let text = lines.join("\n");
    let mut patterns = resource_patterns(&lines, report);
    if !text.contains("expand(") {
        return;
    }
    // An `expand` with no `filesMatching` around it expands every file.
    if patterns.is_empty() {
        patterns.push("**".to_string());
    }

    let mut properties: Vec<(String, manifest::Template)> = Vec::new();
    let mut add = |name: &str, template: manifest::Template| {
        if !properties.iter().any(|(n, _)| n == name) {
            properties.push((name.to_string(), template));
        }
    };
    let project_value = |expression: &str| -> Option<manifest::Template> {
        let e = expression.trim();
        match e {
            "version" | "project.version" | "rootProject.version" => {
                Some(placeholder(Placeholder::ProjectVersion))
            }
            "name" | "project.name" | "rootProject.name" => {
                Some(placeholder(Placeholder::ProjectName))
            }
            _ => vars
                .evaluate(e)
                .ok()
                .map(|(v, _)| manifest::Template::literal(&v)),
        }
    };
    for call in expand_arguments(&text) {
        let call = call.trim();
        if matches!(
            call,
            "project.properties" | "properties" | "project.getProperties()"
        ) {
            add("version", placeholder(Placeholder::ProjectVersion));
            add("name", placeholder(Placeholder::ProjectName));
            for key in ["group", "description"] {
                if let Some(Ok((v, _))) =
                    assignment_expression(script, key).map(|e| vars.evaluate(&e))
                {
                    add(key, manifest::Template::literal(&v));
                }
            }
            report.review(
                "`expand(project.properties)` — resources.properties holds `version`, `name`, \
                 `group` and `description`; add any other property the resources name"
                    .to_string(),
            );
            continue;
        }
        for entry in split_top_level(call) {
            // `version: project.version` (Groovy), `"version" to project.version` (Kotlin).
            let (key, value) = if let Some((k, v)) = entry.split_once(" to ") {
                (k, v)
            } else if let Some((k, v)) = entry.split_once(':') {
                (k, v)
            } else {
                report.skipped(format!(
                    "`expand({call})` — `{}` is not a `name: value` pair",
                    entry.trim()
                ));
                continue;
            };
            let key = key.trim().trim_matches(['"', '\'']);
            match project_value(value) {
                Some(t)
                    if crate::expand::valid_property_name(key)
                        && key != "project.name"
                        && key != "project.version" =>
                {
                    add(key, t);
                }
                _ => report.skipped(format!(
                    "`expand` property `{key}` — its value is computed (`{}`)",
                    value.trim()
                )),
            }
        }
    }

    report.migrated(format!(
        "resources.expand = [{}] (from `processResources`)",
        patterns.join(", ")
    ));
    out.resources.expand = patterns;
    out.resources.properties = properties;
    if out.resources.properties.is_empty() {
        report.review(
            "resources.expand — no property was read from `expand(...)`; only \
             `${project.name}` and `${project.version}` are known"
                .to_string(),
        );
    }
}

/// The `filesMatching` patterns in `processResources { }`'s lines, reporting
/// what else is there: jrs copies resources as they are.
fn resource_patterns(lines: &[&str], report: &mut Report) -> Vec<String> {
    let mut patterns: Vec<String> = Vec::new();
    for line in lines {
        let trimmed = line.trim();
        let compact: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
        if compact.starts_with("filesMatching") {
            let found = quoted(trimmed);
            if found.is_empty() {
                report.skipped(format!("`{trimmed}` — its patterns are computed"));
            }
            for p in found {
                if !patterns.contains(&p) {
                    patterns.push(p);
                }
            }
        } else if !compact.starts_with("expand(")
            && !compact.starts_with("filteringCharset")
            // A tie to another task is the task pass's, which reports it.
            && !compact.starts_with("dependsOn")
            && !compact.starts_with("mustRunAfter")
            && !compact.starts_with("finalizedBy")
            && !compact.chars().all(|c| matches!(c, '{' | '}' | ')'))
        {
            report.skipped(format!(
                "`processResources {{ {trimmed} }}` — jrs copies resources as they are, \
                 expanding only what `[resources]` names"
            ));
        }
    }
    patterns
}

/// A template that is one placeholder, `{project.version}` say.
fn placeholder(p: Placeholder) -> manifest::Template {
    manifest::Template {
        raw: format!("{{{}}}", p.name()),
        segments: vec![manifest::Segment::Placeholder(p)],
    }
}

/// `processResources { }`, and its `tasks.processResources` /
/// `tasks.named('processResources')` / `tasks.withType(ProcessResources)`
/// spellings.
fn is_process_resources_block(header: &str) -> bool {
    let compact: String = header.chars().filter(|c| !c.is_whitespace()).collect();
    [
        "processResources{",
        "tasks.processResources{",
        "tasks.named('processResources')",
        "tasks.named(\"processResources\")",
        "tasks.named<ProcessResources>(\"processResources\")",
        "tasks.withType(ProcessResources)",
        "tasks.withType<ProcessResources>",
    ]
    .iter()
    .any(|h| compact.starts_with(h))
}

/// The argument of every `expand(...)` in `text`, brackets balanced.
fn expand_arguments(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find("expand(") {
        let after = &rest[i + "expand(".len()..];
        let mut depth = 1usize;
        let mut end = None;
        for (j, c) in after.char_indices() {
            match c {
                '(' | '[' => depth += 1,
                ')' | ']' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(j);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(end) = end else { break };
        out.push(after[..end].to_string());
        rest = &after[end..];
    }
    out
}

/// `a, b(c, d), e` → `a`, `b(c, d)`, `e`.
fn split_top_level(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    let mut current = String::new();
    for c in text.chars() {
        match (quote, c) {
            (Some(q), _) if c == q => quote = None,
            (None, '\'' | '"') => quote = Some(c),
            (None, '(' | '[') => depth += 1,
            (None, ')' | ']') => depth = depth.saturating_sub(1),
            (None, ',') if depth == 0 => {
                out.push(std::mem::take(&mut current));
                continue;
            }
            _ => {}
        }
        current.push(c);
    }
    if !current.trim().is_empty() {
        out.push(current);
    }
    out.into_iter().filter(|e| !e.trim().is_empty()).collect()
}

/// The `jacoco` plugin → `jrs test --coverage`, which needs no plugin, and
/// `jacoco { toolVersion = "..." }` → `test.jacoco-version`.
fn read_jacoco(script: &str, plugins: &[Plugin], out: &mut Manifest, report: &mut Report) {
    if !plugins.iter().any(|p| p.id == "jacoco") {
        return;
    }
    let version = block_lines(script, "jacoco")
        .iter()
        .find(|l| l.trim().starts_with("toolVersion"))
        .and_then(|l| quoted(l).into_iter().next());
    if let Some(v) = version {
        report.migrated(format!(
            "test.jacoco-version = {v} (from `jacoco {{ toolVersion }}`)"
        ));
        out.test.jacoco_version = Some(v);
    }
    report.review(
        "plugin `jacoco` — coverage is a flag in jrs, not a task: `jrs test --coverage` \
         writes the XML and HTML reports into target/coverage"
            .to_string(),
    );
}

/// The statements of `name { }`, whether the block spans lines or is
/// written on one, as `checkstyle { toolVersion = '10.12.0' }`.
fn block_statements(script: &str, name: &str) -> Vec<String> {
    let mut out: Vec<String> = block_lines(script, name)
        .iter()
        .map(|l| l.trim().to_string())
        .collect();
    for line in script.lines().map(str::trim) {
        if let Some(rest) = line.strip_prefix(name)
            && let Some(body) = rest.trim_start().strip_prefix('{')
            && let Some(body) = body.trim_end().strip_suffix('}')
        {
            out.extend(body.split(';').map(|s| s.trim().to_string()));
        }
    }
    out
}

/// The value of `key` in `name { }`: `key = "x"`, or `key.set("x")` in the
/// Kotlin DSL.
fn block_setting(script: &str, name: &str, key: &str) -> Option<String> {
    block_statements(script, name)
        .iter()
        .find(|l| l.starts_with(key))
        .and_then(|l| quoted(l).into_iter().next())
}

fn tool_version(script: &str, name: &str) -> Option<String> {
    block_setting(script, name, "toolVersion")
}

/// The `checkstyle` plugin → a Checkstyle task: its configuration file,
/// `config_loc` and `configProperties` as system properties, and the
/// `checkstyle` configuration's jars, nohttp's among them when its plugin is
/// applied. Whether nohttp's plugin was, which this reports.
fn read_checkstyle(
    script: &str,
    plugins: &[Plugin],
    vars: &mut Variables,
    out: &mut Manifest,
    report: &mut Report,
) -> bool {
    use super::checks;
    use crate::checkers::{self, CheckstyleExtras, Tool};

    let from = "plugin `checkstyle`";
    let mut extras = CheckstyleExtras::default();
    let mut version = tool_version(script, "checkstyle");
    // The `checkstyle` configuration: Checkstyle at a version of the
    // build's choosing, and the jars its configuration's checks are in.
    for dep in checkstyle_dependencies(script, vars, report) {
        if dep.group == "com.puppycrawl.tools" && dep.artifact == "checkstyle" {
            version = Some(dep.version);
        } else {
            extras.dependencies.push(dep);
        }
    }
    let version = checks::version(Tool::Checkstyle, version);
    // Gradle's own default, which it requires to exist.
    let config = block_setting(script, "checkstyle", "configFile")
        .unwrap_or_else(|| "config/checkstyle/checkstyle.xml".to_string());
    // Gradle sets `config_loc` to the configuration directory, whatever
    // the configuration file; the task runs in the project root, which
    // is what Gradle's default resolves against.
    let directory = block_setting(script, "checkstyle", "configDir")
        .unwrap_or_else(|| "config/checkstyle".to_string());
    extras.properties.push((
        "config_loc".to_string(),
        manifest::Template::literal(&directory).raw,
    ));
    if let Some(statement) = block_statements(script, "checkstyle")
        .into_iter()
        .find(|l| l.starts_with("configProperties"))
    {
        let value = statement["configProperties".len()..]
            .trim_start()
            .trim_start_matches('=');
        match super::gradle_generated::map_pairs(value) {
            Some(pairs) => extras.properties.extend(
                pairs
                    .into_iter()
                    .map(|(k, v)| (k, manifest::Template::literal(&v).raw)),
            ),
            None => report.skipped(format!(
                "`{statement}` — not a map of literals; add its properties to the \
                 Checkstyle task's JAVA_TOOL_OPTIONS by hand"
            )),
        }
    }
    // nohttp's plugin puts its check on the `checkstyle` configuration.
    let nohttp = plugins.iter().find(|p| p.id == NOHTTP_PLUGIN);
    if let Some(nohttp) = nohttp {
        let jar = nohttp
            .version
            .as_ref()
            .map(|v| Dependency::new("io.spring.nohttp", "nohttp-checkstyle", v));
        let added = jar.is_some_and(|jar| {
            let fresh = !extras
                .dependencies
                .iter()
                .any(|d| d.group == jar.group && d.artifact == jar.artifact);
            if fresh {
                extras.dependencies.push(jar);
            }
            true
        });
        report.skipped(format!(
            "plugin `{NOHTTP_PLUGIN}` — its `checkstyleNohttp` task has no counterpart; \
             its check is a Checkstyle configuration (NoHttpCheck) a Checkstyle task can \
             run{}",
            if added {
                ", and nohttp-checkstyle is on the `checkstyle` task's classpath"
            } else {
                ""
            }
        ));
    }
    let task = checkers::checkstyle(
        "checkstyle",
        &version,
        &config,
        &checks::java_dirs(out),
        &extras,
    );
    checks::add(out, task.map(|t| vec![t]), Tool::Checkstyle, from, report);
    nohttp.is_some()
}

/// nohttp's Gradle plugin, which runs its check through Checkstyle.
const NOHTTP_PLUGIN: &str = "io.spring.nohttp";

/// The coordinates declared on the `checkstyle` configuration in
/// `dependencies { }`; one jrs cannot read is reported.
fn checkstyle_dependencies(
    script: &str,
    vars: &mut Variables,
    report: &mut Report,
) -> Vec<Dependency> {
    let mut deps = Vec::new();
    for line in block_lines(script, "dependencies") {
        let trimmed = line.trim();
        if leading_word(trimmed).as_deref() != Some("checkstyle") {
            continue;
        }
        match literal_gav(trimmed, vars) {
            Ok(Some((dep, names))) => {
                vars.used_by_dependency(&names);
                deps.push(dep);
            }
            Ok(None) => report.skipped(format!(
                "`{trimmed}` — not a group:artifact:version jrs can read; add it to the \
                 Checkstyle task's dependencies by hand"
            )),
            Err(why) => report.skipped(format!(
                "`{trimmed}` — {why}; add it to the Checkstyle task's dependencies by hand"
            )),
        }
    }
    deps
}

/// Spotless's googleJavaFormat and ktfmt steps → `format` and
/// `format-check` tasks. Whether there was either.
fn read_spotless(script: &str, out: &mut Manifest, report: &mut Report) -> bool {
    use super::checks;
    use crate::checkers::{self, Tool};

    let block = block_lines(script, "spotless").join("\n");
    // `googleJavaFormat('1.17.0').aosp()`, `ktfmt("0.46").googleStyle()`.
    let call = |name: &str| {
        let rest = block.split(&format!("{name}(")).nth(1)?;
        let args = rest.split(')').next().unwrap_or_default();
        let tail = rest.lines().next().unwrap_or_default().to_string();
        Some((quoted(args).into_iter().next(), tail))
    };
    let java = call("googleJavaFormat");
    let kotlin = call("ktfmt");
    if let Some((given, tail)) = &java {
        let version = checks::version(Tool::GoogleJavaFormat, given.clone());
        let tasks = checkers::google_java_format(&version, tail.contains(".aosp()"));
        checks::add(
            out,
            tasks.map(Vec::from),
            Tool::GoogleJavaFormat,
            "plugin `com.diffplug.spotless` (googleJavaFormat)",
            report,
        );
    }
    if let Some((given, tail)) = &kotlin {
        let version = checks::version(Tool::Ktfmt, given.clone());
        let style = if tail.contains("googleStyle") {
            Some("--google-style")
        } else if tail.contains("kotlinlangStyle") {
            Some("--kotlinlang-style")
        } else {
            None
        };
        let tasks = checkers::ktfmt(&version, style, &checks::kotlin_dirs(out)).map(|tasks| {
            // Beside google-java-format's, they need names of their own.
            let mut tasks = Vec::from(tasks);
            if java.is_some() {
                for t in &mut tasks {
                    t.task.name = t.task.name.replacen("format", "format-kotlin", 1);
                }
            }
            tasks
        });
        checks::add(
            out,
            tasks,
            Tool::Ktfmt,
            "plugin `com.diffplug.spotless` (ktfmt)",
            report,
        );
    }
    if java.is_none() && kotlin.is_none() {
        return false;
    }
    if block.contains("palantirJavaFormat")
        || block.contains("eclipse(")
        || block.contains("prettier")
        || block.contains("licenseHeader")
    {
        report.review(
            "plugin `com.diffplug.spotless` — only its googleJavaFormat and ktfmt steps \
             became tasks; the others in `spotless { }` did not"
                .to_string(),
        );
    }
    true
}

/// The plugin ids of formatters and checkers this translated into tasks
/// (`super::checks`), and of the SBOM and licence report plugins jrs has a
/// command for.
fn read_checkers(
    script: &str,
    plugins: &[Plugin],
    vars: &mut Variables,
    out: &mut Manifest,
    report: &mut Report,
) -> Vec<&'static str> {
    use super::checks;
    use crate::checkers::{self, Tool};

    let applied = |id: &str| plugins.iter().any(|p| p.id == id);
    let mut done = Vec::new();
    if applied("com.diffplug.spotless") && read_spotless(script, out, report) {
        done.push("com.diffplug.spotless");
    }
    if applied("checkstyle") {
        if read_checkstyle(script, plugins, vars, out, report) {
            done.push(NOHTTP_PLUGIN);
        }
        done.push("checkstyle");
    }
    if applied("pmd") {
        let given = tool_version(script, "pmd");
        if given.as_deref().is_some_and(|v| !v.starts_with("7.")) {
            report.review(format!(
                "plugin `pmd` — `toolVersion` {} is not PMD 7, which jrs's task runs; \
                 rules may have moved",
                given.as_deref().unwrap_or_default()
            ));
        }
        let version = match given {
            Some(v) if v.starts_with("7.") => v,
            _ => Tool::Pmd.default_version().to_string(),
        };
        let rulesets: Vec<String> = block_statements(script, "pmd")
            .iter()
            .filter(|l| l.starts_with("ruleSetFiles") || l.starts_with("ruleSets"))
            .flat_map(|l| quoted(l))
            .collect();
        // Gradle's default rule set.
        let rulesets = if rulesets.is_empty() {
            "category/java/errorprone.xml".to_string()
        } else {
            rulesets.join(",")
        };
        let task = checkers::pmd("pmd", &version, &checks::java_dirs(out), &rulesets);
        checks::add(
            out,
            task.map(|t| vec![t]),
            Tool::Pmd,
            "plugin `pmd`",
            report,
        );
        done.push("pmd");
    }
    // An SBOM and a licence report are commands in jrs, not tasks.
    if applied("org.cyclonedx.bom") {
        report.review(
            "plugin `org.cyclonedx.bom` — the SBOM is a flag in jrs: `jrs package --sbom` \
             writes target/<name>-<version>-cyclonedx.json"
                .to_string(),
        );
        done.push("org.cyclonedx.bom");
    }
    if applied("com.github.jk1.dependency-license-report") {
        report.review(
            "plugin `com.github.jk1.dependency-license-report` — `jrs licenses` lists each \
             dependency's licence and flags the ones that declare none"
                .to_string(),
        );
        done.push("com.github.jk1.dependency-license-report");
    }
    if applied("com.github.spotbugs") {
        let version = checks::version(Tool::SpotBugs, tool_version(script, "spotbugs"));
        let task = checkers::spotbugs(&version);
        checks::add(
            out,
            task.map(|t| vec![t]),
            Tool::SpotBugs,
            "plugin `com.github.spotbugs`",
            report,
        );
        done.push("com.github.spotbugs");
    }
    done
}

/// `jar { }`, and the `tasks.jar` / `tasks.named('jar')` /
/// `tasks.withType(Jar)` spellings of it.
fn is_jar_block(header: &str) -> bool {
    let compact: String = header.chars().filter(|c| !c.is_whitespace()).collect();
    [
        "jar{",
        "tasks.jar{",
        "tasks.named('jar')",
        "tasks.named(\"jar\")",
        "tasks.named<Jar>(\"jar\")",
        "tasks.getByName<Jar>(\"jar\")",
        "tasks.withType(Jar)",
        "tasks.withType<Jar>",
    ]
    .iter()
    .any(|start| compact.starts_with(start))
}

/// Every `name`/value-expression pair the `attributes` calls in `text` set:
/// `attributes('K': v, ...)` and `attributes 'K': v` in Groovy,
/// `attributes("K" to v, ...)`, `attributes(mapOf(...))` and
/// `attributes["K"] = v` in Kotlin. Quoted text is never mistaken for the call.
fn jar_attribute_pairs(text: &str) -> Vec<(String, String)> {
    const CALL: &str = "attributes";
    let chars: Vec<char> = text.chars().collect();
    let is_ident = |c: char| c.is_alphanumeric() || c == '_';
    let line_end = |from: usize| {
        chars[from..]
            .iter()
            .position(|c| *c == '\n')
            .map_or(chars.len(), |p| from + p)
    };
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\'' || c == '"' {
            i = skip_quoted(&chars, i);
            continue;
        }
        let at_call = chars[i..].starts_with(&CALL.chars().collect::<Vec<_>>())
            && (i == 0 || !is_ident(chars[i - 1]))
            && !chars.get(i + CALL.len()).copied().is_some_and(is_ident);
        if !at_call {
            i += 1;
            continue;
        }
        let mut j = i + CALL.len();
        while chars.get(j).is_some_and(|c| *c == ' ' || *c == '\t') {
            j += 1;
        }
        match chars.get(j) {
            Some('[') => {
                // `attributes["K"] = v`
                let end = line_end(j);
                let segment: String = chars[j + 1..end].iter().collect();
                if let Some((name, rest)) = first_literal(&segment)
                    && let Some(value) = rest
                        .trim_start()
                        .strip_prefix(']')
                        .and_then(|r| r.trim_start().strip_prefix('='))
                {
                    out.push((name, value.trim().to_string()));
                }
                i = end;
            }
            Some('(') => {
                let end = closing_paren(&chars, j);
                let inner: String = chars[j + 1..end].iter().collect();
                attribute_items(&inner, &mut out);
                i = end + 1;
            }
            _ => {
                // Groovy's command syntax runs to the end of the line, and on
                // over any line that ends in a comma.
                let mut end = line_end(j);
                while end < chars.len()
                    && chars[j..end]
                        .iter()
                        .collect::<String>()
                        .trim_end()
                        .ends_with(',')
                {
                    end = line_end(end + 1);
                }
                let segment: String = chars[j..end].iter().collect();
                attribute_items(&segment, &mut out);
                i = end;
            }
        }
    }
    out
}

/// The index just past the string literal that opens at `start`.
fn skip_quoted(chars: &[char], start: usize) -> usize {
    let quote = chars[start];
    let mut i = start + 1;
    while i < chars.len() {
        match chars[i] {
            '\\' => i += 2,
            c if c == quote => return i + 1,
            _ => i += 1,
        }
    }
    chars.len()
}

/// The index of the `)` that closes the `(` at `open`, or the end of `chars`.
fn closing_paren(chars: &[char], open: usize) -> usize {
    let mut depth = 0usize;
    let mut i = open;
    while i < chars.len() {
        match chars[i] {
            '\'' | '"' => {
                i = skip_quoted(chars, i);
                continue;
            }
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return i;
                }
            }
            _ => {}
        }
        i += 1;
    }
    chars.len()
}

/// The `'K': v` / `"K" to v` items of one `attributes` argument list.
fn attribute_items(list: &str, out: &mut Vec<(String, String)>) {
    let list = list.trim();
    let list = list
        .strip_prefix("mapOf(")
        .and_then(|l| l.strip_suffix(')'))
        .unwrap_or(list);
    let chars: Vec<char> = list.chars().collect();
    let mut items = Vec::new();
    let (mut start, mut depth, mut i) = (0, 0usize, 0);
    while i < chars.len() {
        match chars[i] {
            '\'' | '"' => {
                i = skip_quoted(&chars, i);
                continue;
            }
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                items.push(chars[start..i].iter().collect::<String>());
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    items.push(chars[start..].iter().collect::<String>());

    for item in items {
        let item = item.trim();
        if !item.starts_with(['\'', '"']) {
            continue;
        }
        let Some((name, rest)) = first_literal(item) else {
            continue;
        };
        let rest = rest.trim_start();
        let value = rest
            .strip_prefix(':')
            .or_else(|| rest.strip_prefix("to "))
            .map(str::trim);
        if let Some(value) = value.filter(|v| !v.is_empty()) {
            out.push((name, value.to_string()));
        }
    }
}

/// An attribute's value expression as a `[package.manifest]` value, when it is
/// a literal or names the project's version or name.
fn attribute_value(expression: &str) -> Option<String> {
    let expression = expression.trim().trim_end_matches(';').trim();
    match expression {
        "version"
        | "project.version"
        | "project.version.toString()"
        | "\"$version\""
        | "\"${version}\""
        | "\"${project.version}\"" => return Some("{project.version}".to_string()),
        "project.name" | "rootProject.name" | "\"${project.name}\"" | "\"${rootProject.name}\"" => {
            return Some("{project.name}".to_string());
        }
        _ => {}
    }
    let (literal, rest) = first_literal(expression)?;
    let whole = expression.starts_with(['\'', '"']) && rest.trim().is_empty();
    // A `$` in a double-quoted string is interpolation, which jrs cannot run.
    let interpolated = expression.starts_with('"') && literal.contains('$');
    (whole && !interpolated).then(|| manifest::Template::literal(&literal).raw)
}

/// What the passes before [`report_the_unreadable`] translated, which it
/// would otherwise report.
struct Understood {
    /// The `OpenAPI` Generator plugin's `openApiGenerate { }`.
    openapi: bool,
    /// Every `srcDir` in `sourceSets { }`.
    source_sets: bool,
    /// The formatter and checker plugins that became tasks.
    checkers: Vec<&'static str>,
}

fn report_the_unreadable(
    script: &str,
    settings: &Settings,
    plugins: &[Plugin],
    understood: &Understood,
    out: &Manifest,
    report: &mut Report,
) {
    if !settings.includes.is_empty() {
        report.skipped(format!(
            "settings.gradle includes {} — jrs builds one module per manifest; \
             migrate each with `jrs migrate --path <module>`",
            settings.includes.join(", ")
        ));
    }
    for (needle, what) in [
        (
            "subprojects",
            "`subprojects { }` — per-project configuration",
        ),
        (
            "allprojects",
            "`allprojects { }` — per-project configuration",
        ),
        (
            "sourceSets",
            "`sourceSets { }` — use project.source-dir instead",
        ),
    ] {
        // Source sets a `Test` task runs have become [test.suites], and
        // generated directories their task's outputs.
        if needle == "sourceSets" && (!out.test.suites.is_empty() || understood.source_sets) {
            continue;
        }
        if script.lines().any(|l| l.trim().starts_with(needle)) {
            report.skipped(what.to_string());
        }
    }
    for plugin in plugins {
        // Language plugins and Kotlin's compiler plugins have been reported,
        // migrated or not, by `read_kotlin` and `read_library_languages`.
        let id = plugin.id.as_str();
        // Spring Boot's two and Ktor's have been reported by `read_managed`.
        let understood = matches!(
            id,
            "java"
                | "java-library"
                | "application"
                | "org.springframework.boot"
                | "io.spring.dependency-management"
                | KTOR_PLUGIN
                | "com.guardsquare.proguard"
                | "jacoco"
        ) || SHADOW_PLUGINS.contains(&id)
            || language_plugin(id).is_some()
            || kotlin_compiler_plugin(id).is_some()
            || (understood.openapi && id == super::gradle_generated::OPENAPI_PLUGIN)
            || understood.checkers.contains(&id);
        if !understood {
            report.skipped(format!("plugin `{id}` — jrs has no plugin system"));
        }
    }
}

// ---- JVM languages (JVM_LANGUAGES.md §10) -----------------------------------

/// One plugin the build applies.
struct Plugin {
    id: String,
    /// The version written beside the id, or on the `buildscript { }`
    /// classpath, when jrs could read it.
    version: Option<String>,
    /// Why a version written there could not be read.
    unread: Option<Unread>,
}

impl Plugin {
    fn new(id: String) -> Plugin {
        Plugin {
            id,
            version: None,
            unread: None,
        }
    }
}

/// `id 'x' version 'v'`, `id("x") version "v"`, `kotlin("jvm") version "v"`,
/// and the Kotlin DSL's bare `java` or `groovy`; then the older `apply
/// plugin: 'x'`, at the version its `buildscript { }` classpath names.
fn read_plugins(script: &str, catalog: &Catalog, vars: &mut Variables) -> Vec<Plugin> {
    let mut plugins: Vec<Plugin> = block_lines(script, "plugins")
        .into_iter()
        .filter_map(|line| read_plugin(line, catalog, vars))
        .collect();
    for id in applied_plugins(script) {
        if !plugins.iter().any(|p| p.id == id) {
            plugins.push(Plugin::new(id));
        }
    }
    read_classpath(script, &mut plugins, vars);
    plugins
}

fn read_plugin(line: &str, catalog: &Catalog, vars: &mut Variables) -> Option<Plugin> {
    let trimmed = line.trim();
    // `val kotlinVersion = "2.4.20"`: a variable, read by `Variables`.
    if ["val ", "var ", "def "]
        .iter()
        .any(|k| trimmed.starts_with(k))
    {
        return None;
    }
    // `alias(libs.plugins.kotlin.jvm)`, from the version catalog's [plugins].
    if let Some(args) = trimmed.strip_prefix("alias(") {
        let reference = catalog_reference(args)?;
        let alias = reference.strip_prefix("plugins.")?;
        let (id, version) = catalog.plugin(alias)?;
        return Some(Plugin {
            id: id.clone(),
            version: version.clone(),
            unread: None,
        });
    }
    // `kotlin("jvm")` is Gradle's shorthand for `id("org.jetbrains.kotlin.jvm")`.
    if let Some(args) = trimmed.strip_prefix("kotlin(") {
        let (name, rest) = first_literal(args)?;
        return Some(versioned_plugin(
            format!("org.jetbrains.kotlin.{name}"),
            rest,
            vars,
        ));
    }
    let bare = !trimmed.is_empty()
        && trimmed
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | '`'));
    if bare {
        return Some(Plugin::new(trimmed.trim_matches('`').to_string()));
    }
    let (id, rest) = first_literal(trimmed)?;
    Some(versioned_plugin(id, rest, vars))
}

/// Plugin `id` at the version `rest` names after it: `version "2.2.0"` or
/// `.version("2.2.0")`, a literal or a variable.
fn versioned_plugin(id: String, rest: &str, vars: &mut Variables) -> Plugin {
    let rest = rest.trim_start_matches([')', ' ', '\t', '.']);
    let Some(written) = rest.strip_prefix("version") else {
        return Plugin::new(id);
    };
    let written = written.trim_start();
    let expression = gradle_vars::leading_value(written.strip_prefix('(').unwrap_or(written));
    if expression.is_empty() {
        return Plugin::new(id);
    }
    match vars.evaluate(&expression) {
        Ok((version, names)) => {
            vars.used_by_plugin(&names, &id);
            Plugin {
                id,
                version: Some(version),
                unread: None,
            }
        }
        Err(why) => Plugin {
            id,
            version: None,
            unread: Some(why),
        },
    }
}

/// Where a plugin's version went unread, for the report.
fn unread_version(plugin: &Plugin) -> String {
    plugin.unread.as_ref().map_or_else(
        || "its version is set somewhere jrs does not read (settings, a catalog)".to_string(),
        |why| format!("its version could not be read: {why}"),
    )
}

/// The plugins `apply plugin: 'x'` or `apply(plugin = "x")` applies at the top
/// level of the script.
fn applied_plugins(script: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0isize;
    for line in script.lines() {
        let trimmed = line.trim();
        let compact: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
        let applies = compact.starts_with("applyplugin:") || compact.starts_with("apply(plugin=");
        if depth == 0
            && applies
            && let Some((id, _)) = first_literal(trimmed)
        {
            // The Kotlin plugin's id from before it had a dotted one.
            out.push(if id == "kotlin" {
                "org.jetbrains.kotlin.jvm".to_string()
            } else {
                id
            });
        }
        depth += braces(line).depth;
    }
    out
}

/// The plugins a `buildscript { }` classpath carries, by the artifact that
/// carries them: `group`, `artifact`, plugin id.
const CLASSPATH_PLUGINS: &[(&str, &str, &str)] = &[
    (
        "org.springframework.boot",
        "spring-boot-gradle-plugin",
        "org.springframework.boot",
    ),
    (
        "org.jetbrains.kotlin",
        "kotlin-gradle-plugin",
        "org.jetbrains.kotlin.jvm",
    ),
];

/// A plugin applied without a version takes the one its artifact has on the
/// `buildscript { }` classpath, as builds that `apply plugin:` write it —
/// usually from a variable in the same block.
fn read_classpath(script: &str, plugins: &mut [Plugin], vars: &mut Variables) {
    for line in blocks_where(script, |header| header.starts_with("buildscript")) {
        let trimmed = line.trim();
        if leading_word(trimmed).as_deref() != Some("classpath") {
            continue;
        }
        let Some((_, literal)) = gradle_vars::literals(trimmed).into_iter().next() else {
            continue;
        };
        let mut parts = literal.split(':');
        let (Some(group), Some(artifact)) = (parts.next(), parts.next()) else {
            continue;
        };
        let Some((.., id)) = CLASSPATH_PLUGINS
            .iter()
            .find(|(g, a, _)| *g == group && *a == artifact)
        else {
            continue;
        };
        let Some(plugin) = plugins
            .iter_mut()
            .find(|p| p.id == *id && p.version.is_none())
        else {
            continue;
        };
        match literal_gav(trimmed, vars) {
            Ok(Some((dep, names))) => {
                vars.used_by_plugin(&names, id);
                plugin.version = Some(dep.version);
                plugin.unread = None;
            }
            Ok(None) => {}
            Err(why) => plugin.unread = Some(why),
        }
    }
}

/// The plugins that turn a language on.
fn language_plugin(id: &str) -> Option<Language> {
    match id {
        "org.jetbrains.kotlin.jvm" => Some(Language::Kotlin),
        "scala" => Some(Language::Scala),
        "groovy" => Some(Language::Groovy),
        _ => None,
    }
}

/// `org.jetbrains.kotlin.plugin.spring` → `spring`, and kapt, which is a
/// compiler plugin too.
fn kotlin_compiler_plugin(id: &str) -> Option<&str> {
    if id == "org.jetbrains.kotlin.kapt" {
        return Some("kapt");
    }
    id.strip_prefix("org.jetbrains.kotlin.plugin.")
}

/// The Kotlin plugin's version turns `[kotlin]` on, `jvmToolchain` pins the
/// JDK, and the compiler plugins beside it are reported.
fn read_kotlin(script: &str, plugins: &[Plugin], out: &mut Manifest, report: &mut Report) {
    for plugin in plugins {
        let from = format!("plugin `{}`", plugin.id);
        if language_plugin(&plugin.id) == Some(Language::Kotlin) {
            match &plugin.version {
                Some(version) => {
                    super::enable_language(out, Language::Kotlin, version, &from, report);
                }
                None => report.skipped(format!(
                    "{from} — {}; no [kotlin] table was written",
                    unread_version(plugin)
                )),
            }
        }
    }
    // After the table: a compiler plugin may be applied before the Kotlin one.
    for plugin in plugins {
        if let Some(name) = kotlin_compiler_plugin(&plugin.id) {
            let from = format!("plugin `{}`", plugin.id);
            super::migrate_compiler_plugin(out, name, &from, report);
        }
    }

    // `jvmToolchain(21)`, or the block form when all it says is the version.
    let kotlin = kotlin_lines(script);
    let jdk = kotlin
        .iter()
        .find_map(|l| number_after(l, "jvmToolchain"))
        .or_else(|| {
            kotlin
                .iter()
                .find_map(|l| number_after(l, "JavaLanguageVersion.of"))
        });
    if let Some(jdk) = jdk
        && out.java.jdk.is_none()
    {
        out.java.jdk = Some(jdk);
        report.migrated(format!("java.jdk = {jdk} (from kotlin {{ jvmToolchain }})"));
    }
    read_kotlinc_args(script, out, report);
    read_explicit_api(script, out, report);
}

/// `freeCompilerArgs` → `[kotlin] kotlinc-args`, when every argument is a
/// literal: in `kotlin { compilerOptions { } }`, as start.spring.io writes
/// it, or in the older `kotlinOptions { }` of a `KotlinCompile` task. An
/// `addAll(` or `listOf(` may carry on over several lines.
fn read_kotlinc_args(script: &str, out: &mut Manifest, report: &mut Report) {
    let lines: Vec<&str> = script.lines().map(str::trim).collect();
    let mut args = Vec::new();
    let mut next = 0;
    while next < lines.len() {
        let line = lines[next];
        next += 1;
        if !line.contains("freeCompilerArgs") || line.starts_with("//") {
            continue;
        }
        let mut statement = line.to_string();
        while statement.matches('(').count() > statement.matches(')').count() && next < lines.len()
        {
            statement.push(' ');
            statement.push_str(lines[next]);
            next += 1;
        }
        let literals = quoted(&statement);
        if literals.is_empty()
            || literals.iter().any(|l| l.contains('$'))
            || !only_literals(&statement)
        {
            report.skipped(format!(
                "`{statement}` — not every argument is a literal; set [kotlin] kotlinc-args \
                 by hand"
            ));
            continue;
        }
        args.extend(literals);
    }
    // Compiler options that are switches, set to `true` in `compilerOptions { }`
    // or `kotlinOptions { }`.
    for (option, flag) in [
        ("javaParameters", "-java-parameters"),
        ("allWarningsAsErrors", "-Werror"),
        ("progressiveMode", "-progressive"),
    ] {
        let set = lines.iter().any(|l| {
            let compact: String = l.chars().filter(|c| !c.is_whitespace()).collect();
            compact == format!("{option}=true") || compact == format!("{option}.set(true)")
        });
        if set && !args.iter().any(|a| a == flag) {
            args.push(flag.to_string());
        }
    }
    if args.is_empty() {
        return;
    }
    let Some(kotlin) = out
        .languages
        .iter_mut()
        .find(|c| c.language == Language::Kotlin)
    else {
        report.skipped(format!(
            "freeCompilerArgs {args:?} — no [kotlin] table was written to hold them"
        ));
        return;
    };
    report.migrated(format!(
        "[kotlin] kotlinc-args = {args:?} (from the Kotlin compiler options)"
    ));
    kotlin.compiler_args.extend(args);
}

/// `explicitApi()`, `explicitApiWarning()` or `explicitApi = ExplicitApiMode.Strict`
/// in `kotlin { }` → `[kotlin] main-kotlinc-args`: Gradle's explicit API mode
/// checks a module's main sources and leaves its tests alone, which a shared
/// `kotlinc-args` would not.
fn read_explicit_api(script: &str, out: &mut Manifest, report: &mut Report) {
    let mode = kotlin_lines(script).into_iter().find_map(|line| {
        let compact: String = line.chars().filter(|c| !c.is_whitespace()).collect();
        if compact.contains("explicitApiWarning()") {
            return Some("warning");
        }
        if compact.contains("explicitApi()") {
            return Some("strict");
        }
        let (_, value) = compact.split_once("explicitApi=")?;
        let value = value.trim_end_matches('}');
        if value.ends_with("ExplicitApiMode.Strict") {
            Some("strict")
        } else if value.ends_with("ExplicitApiMode.Warning") {
            Some("warning")
        } else {
            None
        }
    });
    let Some(mode) = mode else {
        return;
    };
    let flag = format!("-Xexplicit-api={mode}");
    let Some(kotlin) = out
        .languages
        .iter_mut()
        .find(|c| c.language == Language::Kotlin)
    else {
        report.skipped(format!(
            "explicitApi — no [kotlin] table was written to hold `{flag}`"
        ));
        return;
    };
    if kotlin.compiler_args.contains(&flag) || kotlin.main_compiler_args.contains(&flag) {
        return;
    }
    report.migrated(format!(
        "[kotlin] main-kotlinc-args = [{flag:?}] (from explicitApi, which checks the main \
         sources only)"
    ));
    kotlin.main_compiler_args.push(flag);
}

/// Whether a `freeCompilerArgs` statement is made of string literals and the
/// few words that put them in a list, and nothing that is worked out when
/// Gradle runs.
fn only_literals(statement: &str) -> bool {
    let mut rest = String::new();
    let mut quote = None;
    for c in statement.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == '"' || c == '\'' => quote = Some(c),
            None => rest.push(c),
        }
    }
    let mut rest = rest.replace("freeCompilerArgs", "");
    for word in ["mutableListOf", "listOf", "arrayOf", "addAll", "add", "set"] {
        rest = rest.replace(word, "");
    }
    rest.chars()
        .all(|c| c.is_whitespace() || "=+.,()[]{}".contains(c))
}

/// `groovy` and `scala` name no version: it is their library's, read out of
/// the dependencies. Then the runtime libraries the tables imply are taken
/// out.
fn read_library_languages(plugins: &[Plugin], out: &mut Manifest, report: &mut Report) {
    for plugin in plugins {
        if let Some(language @ (Language::Scala | Language::Groovy)) = language_plugin(&plugin.id) {
            super::enable_from_library(out, language, &format!("plugin `{}`", plugin.id), report);
        }
    }
    super::drop_implied_libraries(out, report);
}

/// The Guardsquare `ProGuard` plugin (`com.guardsquare.proguard`) → `[obfuscate]`.
/// The plugin's own version is the `ProGuard` release, so it pins `version`; the
/// keep rules and options live in a `proguard { }` task jrs cannot read, so
/// they are flagged for `keep` / `proguard-args`.
fn read_proguard(plugins: &[Plugin], out: &mut Manifest, report: &mut Report) {
    let Some(plugin) = plugins.iter().find(|p| p.id == "com.guardsquare.proguard") else {
        return;
    };
    match &plugin.version {
        Some(version) => {
            report.migrated(format!("obfuscate.version = {version}"));
            report.review(
                "com.guardsquare.proguard — the `proguard { }` task's keep rules and options \
                 do not translate; add them to [obfuscate].keep / proguard-args, then run \
                 `jrs package --obfuscate`"
                    .to_string(),
            );
            out.obfuscate = Some(manifest::ObfuscateConfig {
                version: version.clone(),
                keep: Vec::new(),
                proguard_args: Vec::new(),
            });
        }
        None => report.review(
            "com.guardsquare.proguard — set obfuscate.version to the ProGuard release to pin \
             (the plugin block names no version)"
                .to_string(),
        ),
    }
}

/// The Shadow plugin's ids: John Engelman's original, the `GradleUp` fork it
/// moved to, and the interim fork between them.
const SHADOW_PLUGINS: &[&str] = &[
    "com.github.johnrengelman.shadow",
    "com.gradleup.shadow",
    "io.github.goooler.shadow",
];

/// The Shadow plugin → `jrs package --fat`, and its `shadowJar` task's
/// `relocate` calls → `[package.relocate]`. A `relocate` closure's `exclude`
/// calls come along; `include` narrows a relocation in a way jrs does not, so
/// it is flagged.
fn read_shadow(script: &str, plugins: &[Plugin], out: &mut Manifest, report: &mut Report) {
    let Some(plugin) = plugins
        .iter()
        .find(|p| SHADOW_PLUGINS.contains(&p.id.as_str()))
    else {
        return;
    };
    let before = out.package.relocate.len();
    let lines = blocks_where(script, is_shadow_block);
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i].trim();
        i += 1;
        let Some(call) = line
            .strip_prefix("relocate")
            .filter(|rest| rest.starts_with(['(', ' ', '\t']))
        else {
            continue;
        };
        // `relocate 'a', 'b'` or `relocate("a", "b")`, perhaps opening a
        // closure that runs on over the lines below. A `{` in a string
        // (`"${prefix}.guava"`) opens nothing.
        let (head, mut closure) = match braces(call).first {
            Some(at) => (&call[..at], call[at + 1..].to_string()),
            None => (call, String::new()),
        };
        let mut depth = braces(call).depth;
        while depth > 0 && i < lines.len() {
            let next = lines[i];
            i += 1;
            depth += braces(next).depth;
            closure.push('\n');
            closure.push_str(next);
        }
        let literals = quoted(head);
        let [pattern, shaded, ..] = literals.as_slice() else {
            report.skipped(format!(
                "shadowJar `{line}` — its packages are not string literals"
            ));
            continue;
        };
        let mut excludes = Vec::new();
        for statement in closure.split(['\n', ';', '}']).map(str::trim) {
            if statement.starts_with("exclude") {
                excludes.extend(quoted(statement));
            } else if statement.starts_with("include") {
                report.review(format!(
                    "shadowJar — the relocation of `{pattern}` has `include`; jrs relocates \
                     the whole package, less its `exclude` list"
                ));
            }
        }
        super::add_relocation(out, report, "shadowJar", pattern, shaded, &excludes);
    }
    let relocated = if out.package.relocate.len() > before {
        ", with the relocations above"
    } else {
        ""
    };
    report.review(format!(
        "plugin `{}` — `jrs package --fat` builds the shadow jar{relocated}",
        plugin.id
    ));
}

/// The braces on a line outside its string literals: where the first one
/// opens, and how far the line leaves the nesting from where it found it.
struct Braces {
    first: Option<usize>,
    depth: isize,
}

fn braces(line: &str) -> Braces {
    let mut out = Braces {
        first: None,
        depth: 0,
    };
    let mut quote = None;
    for (at, c) in line.char_indices() {
        match (quote, c) {
            (None, '\'' | '"') => quote = Some(c),
            (Some(open), _) if c == open => quote = None,
            (None, '{') => {
                out.first.get_or_insert(at);
                out.depth += 1;
            }
            (None, '}') => out.depth -= 1,
            _ => {}
        }
    }
    out
}

fn is_shadow_block(header: &str) -> bool {
    let compact: String = header.chars().filter(|c| !c.is_whitespace()).collect();
    [
        "shadowJar{",
        "tasks.shadowJar{",
        "tasks.named('shadowJar')",
        "tasks.named(\"shadowJar\")",
        "tasks.named<ShadowJar>(\"shadowJar\")",
        "tasks.withType(ShadowJar)",
        "tasks.withType<ShadowJar>",
    ]
    .iter()
    .any(|start| compact.starts_with(start))
}

/// The `kotlin { }` extension's lines, opening lines included: `kotlin {
/// jvmToolchain(21) }` is as often written on one line as on three.
fn kotlin_lines(script: &str) -> Vec<&str> {
    let mut lines: Vec<&str> = script
        .lines()
        .filter(|l| is_kotlin_block(l.trim()) || l.trim().starts_with("kotlin."))
        .collect();
    lines.extend(blocks_where(script, is_kotlin_block));
    lines
}

fn is_kotlin_block(header: &str) -> bool {
    let compact: String = header.chars().filter(|c| !c.is_whitespace()).collect();
    compact.starts_with("kotlin{")
}

/// `kotlin("reflect")` → `reflect`, and `kotlin("stdlib", "2.1.0")` with its
/// own version.
fn kotlin_notation(text: &str) -> Option<(String, Option<String>)> {
    let at = text.find("kotlin(")?;
    if text[..at].ends_with(|c: char| c.is_alphanumeric() || c == '_' || c == '.') {
        return None;
    }
    let args = &text[at + "kotlin(".len()..];
    let args = &args[..args.find(')')?];
    let mut literals = quoted(args).into_iter();
    Some((literals.next()?, literals.next()))
}

/// `kotlin("<module>")` is `org.jetbrains.kotlin:kotlin-<module>` at the Kotlin
/// plugin's version, with two readings of jrs's own.
fn kotlin_dependency(
    text: &str,
    module: &str,
    version: Option<&str>,
    report: &mut Report,
) -> Option<Dependency> {
    let Some(version) = version else {
        report.skipped(format!(
            "`{text}` — `kotlin(\"{module}\")` takes the Kotlin plugin's version, and no \
             [kotlin] version was migrated"
        ));
        return None;
    };
    let artifact = match module {
        "stdlib" => "kotlin-stdlib".to_string(),
        // Kotlin 2's stdlib has the classes these once added; they are empty.
        "stdlib-jdk7" | "stdlib-jdk8" => {
            report.migrated(format!(
                "`{text}` — read as kotlin-stdlib, which has had the -jdk7/-jdk8 classes \
                 since Kotlin 1.8"
            ));
            "kotlin-stdlib".to_string()
        }
        "test" => {
            report.review(format!(
                "`{text}` → org.jetbrains.kotlin:kotlin-test-junit5 — Gradle picks \
                 kotlin-test's framework variant by capability, from the test task's \
                 framework; jrs picked the JUnit 5 one"
            ));
            "kotlin-test-junit5".to_string()
        }
        other => format!("kotlin-{other}"),
    };
    Some(Dependency::new("org.jetbrains.kotlin", artifact, version))
}

// ---- text helpers ----------------------------------------------------------

/// Remove `//` and `/* */` comments, leaving line structure intact.
#[must_use]
pub fn strip_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_block = false;
    let mut in_string: Option<char> = None;

    while let Some(c) = chars.next() {
        if in_block {
            if c == '*' && chars.peek() == Some(&'/') {
                chars.next();
                in_block = false;
            } else if c == '\n' {
                out.push('\n');
            }
            continue;
        }
        if let Some(quote) = in_string {
            out.push(c);
            if c == '\\' {
                if let Some(next) = chars.next() {
                    out.push(next);
                }
            } else if c == quote {
                in_string = None;
            }
            continue;
        }
        match c {
            '\'' | '"' => {
                in_string = Some(c);
                out.push(c);
            }
            '/' if chars.peek() == Some(&'/') => {
                for skipped in chars.by_ref() {
                    if skipped == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                in_block = true;
            }
            _ => out.push(c),
        }
    }
    out
}

/// Every single- or double-quoted literal on a line.
#[must_use]
pub fn quoted(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\'' && c != '"' {
            continue;
        }
        let mut value = String::new();
        for inner in chars.by_ref() {
            if inner == c {
                break;
            }
            value.push(inner);
        }
        out.push(value);
    }
    out
}

/// The lines inside a top-level `name { ... }` block, brace-balanced.
#[must_use]
pub fn block_lines<'a>(script: &'a str, name: &str) -> Vec<&'a str> {
    blocks_where(script, |header| header.starts_with(name))
}

/// The lines inside every block whose opening line satisfies `header`.
fn blocks_where(script: &str, header: impl Fn(&str) -> bool) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut inside = false;

    for line in script.lines() {
        let opens = line.matches('{').count();
        let closes = line.matches('}').count();
        if !inside {
            if header(line.trim()) && opens > 0 {
                depth = opens.saturating_sub(closes);
                inside = depth > 0;
            }
            continue;
        }
        let next = (depth + opens).saturating_sub(closes);
        if next == 0 {
            // The line that closes the block is punctuation, not content.
            inside = false;
            continue;
        }
        out.push(line);
        depth = next;
    }
    out
}

/// The first quoted literal in `text`, and what follows its closing quote.
fn first_literal(text: &str) -> Option<(String, &str)> {
    let start = text.find(['\'', '"'])?;
    let quote = &text[start..=start];
    let body = &text[start + 1..];
    let end = body.find(quote)?;
    Some((body[..end].to_string(), &body[end + 1..]))
}

/// The whole number right after `needle`: `jvmToolchain(21)`,
/// `JavaLanguageVersion.of(17)`.
fn number_after(line: &str, needle: &str) -> Option<u32> {
    let rest = line.split(needle).nth(1)?;
    let digits: String = rest
        .trim_start_matches(['(', ' '])
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().ok()
}

/// The right-hand side of the first top-level-looking `name = ...`
/// assignment, as written, for [`Variables::evaluate`](super::gradle_vars).
fn assignment_expression(script: &str, name: &str) -> Option<String> {
    script.lines().find_map(|line| {
        let rest = line.trim().strip_prefix(name)?.trim_start();
        let rest = rest.strip_prefix('=')?.trim().trim_end_matches(';').trim();
        (!rest.is_empty()).then(|| rest.to_string())
    })
}

/// The value of a `name = <literal>` assignment anywhere in the script.
#[must_use]
pub fn assignment(script: &str, name: &str) -> Option<String> {
    script.lines().find_map(|line| {
        let trimmed = line.trim();
        let rest = trimmed.strip_prefix(name)?;
        let rest = rest.trim_start();
        let rest = rest.strip_prefix('=')?.trim();
        quoted(rest)
            .into_iter()
            .next()
            .or_else(|| Some(rest.trim_end_matches(['(', ')', ';']).to_string()))
            .filter(|v| !v.is_empty())
    })
}

fn leading_word(line: &str) -> Option<String> {
    let word: String = line
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect();
    (!word.is_empty()).then_some(word)
}

/// `implementation(libs.commons.lang3)` → `commons.lang3`
fn catalog_reference(line: &str) -> Option<String> {
    let start = line.find("libs.")?;
    let rest = &line[start + "libs.".len()..];
    let reference: String = rest
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '.' || *c == '_' || *c == '-')
        .collect();
    (!reference.is_empty()).then_some(reference.trim_end_matches('.').to_string())
}

/// `g:a:v`, `g:a:v:classifier`, or `g:a:v@jar`.
fn parse_gav(text: &str) -> Option<Dependency> {
    // `"com.example:thing:$version"` is a Groovy template, not a coordinate.
    // Accepting it would put a literal `$version` in the manifest, which is a
    // worse outcome than saying jrs could not read the line.
    if text.contains('$') {
        return None;
    }
    let (text, extension) = match text.split_once('@') {
        Some((coordinate, ext)) => (coordinate, Some(ext)),
        None => (text, None),
    };
    if extension.is_some_and(|e| e != "jar") {
        return None;
    }
    let parts: Vec<&str> = text.split(':').map(str::trim).collect();
    if !(3..=4).contains(&parts.len()) || parts.iter().any(|p| p.is_empty()) {
        return None;
    }
    let mut dep = Dependency::new(parts[0], parts[1], parts[2]);
    dep.classifier = parts.get(3).map(ToString::to_string);
    Some(dep)
}

/// `g:a`: a library whose version a platform or BOM supplies.
fn parse_ga(text: &str) -> Option<Dependency> {
    if text.contains(['$', '@']) {
        return None;
    }
    let parts: Vec<&str> = text.split(':').map(str::trim).collect();
    match parts.as_slice() {
        [g, a] if !g.is_empty() && !a.is_empty() => Some(Dependency::new(*g, *a, "")),
        _ => None,
    }
}

/// The first string literal in `text` as a `g:a:v` coordinate, with the
/// variables in it replaced by their values, and the variables it named.
/// `Ok(None)` when it is no coordinate; an error names a variable jrs could
/// not read.
fn literal_gav(
    text: &str,
    vars: &Variables,
) -> std::result::Result<Option<(Dependency, Vec<String>)>, Unread> {
    let Some((quote, literal)) = gradle_vars::literals(text).into_iter().next() else {
        return Ok(None);
    };
    if !literal.contains(':') {
        return Ok(None);
    }
    // The osdetector plugin's classifier is jrs's `{os-classifier}`.
    let literal = if quote == '"' {
        literal
            .replace("${osdetector.classifier}", OS_CLASSIFIER)
            .replace("$osdetector.classifier", OS_CLASSIFIER)
    } else {
        literal
    };
    let (coordinate, names) = if quote == '"' && literal.contains('$') {
        vars.interpolate(&literal)?
    } else {
        (literal, Vec::new())
    };
    Ok(parse_gav(&coordinate).map(|dep| (dep, names)))
}

/// `implementation group: 'g', name: 'a', version: 'v'` (and `classifier:`),
/// or the Kotlin DSL's `implementation(group = "g", name = "a", version = "v")`,
/// each value a literal or a variable, and the variables it named. `None`
/// when `line` is neither. Without a version, the version is left to
/// `[managed]`; one that cannot be read is an error, never an empty version.
fn parse_map_notation(
    line: &str,
    vars: &Variables,
) -> Option<std::result::Result<(Dependency, Vec<String>), Unread>> {
    let group = gradle_vars::map_field(line, "group")?;
    let artifact = gradle_vars::map_field(line, "name")?;
    let mut names = Vec::new();
    let mut read = |expression: &str| {
        vars.evaluate(expression).map(|(value, used)| {
            names.extend(used);
            value
        })
    };
    let dep = (|| {
        let (group, artifact) = (read(&group)?, read(&artifact)?);
        let version = match gradle_vars::map_field(line, "version") {
            Some(version) => read(&version)?,
            None => String::new(),
        };
        let mut dep = Dependency::new(group, artifact, version);
        dep.classifier = gradle_vars::map_field(line, "classifier")
            .map(|c| match c.trim() {
                "osdetector.classifier" => Ok(OS_CLASSIFIER.to_string()),
                c => read(c),
            })
            .transpose()?;
        Ok(dep)
    })();
    Some(dep.map(|dep| (dep, names)))
}

/// `JavaVersion.VERSION_21`, `21`, `'1.8'`, `JavaVersion.VERSION_1_8`.
fn java_version(raw: &str) -> Option<u32> {
    let t = raw.trim().trim_matches(['\'', '"']);
    if let Some(rest) = t.strip_prefix("JavaVersion.VERSION_") {
        let rest = rest.strip_prefix("1_").unwrap_or(rest);
        return rest.parse().ok();
    }
    if let Some(rest) = t.strip_prefix("1.") {
        return rest.parse().ok();
    }
    t.parse().ok()
}

/// A readable name for a repository URL, since Gradle rarely gives one.
pub(super) fn repository_name(url: &str) -> String {
    url.trim_start_matches("https://")
        .trim_start_matches("http://")
        .split(['/', '.'])
        .find(|s| !s.is_empty() && *s != "www")
        .unwrap_or("repository")
        .to_string()
}

/// Kept so `migrate::mod` can name the file it looked for.
#[must_use]
pub fn build_file_names() -> [&'static str; 2] {
    ["build.gradle", "build.gradle.kts"]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct Dir {
        path: PathBuf,
    }

    impl Dir {
        fn new(name: &str) -> Dir {
            let path =
                std::env::temp_dir().join(format!("jrs-gradle-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Dir { path }
        }

        fn write(&self, name: &str, contents: &str) -> PathBuf {
            let file = self.path.join(name);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, contents).unwrap();
            file
        }

        fn migrate(&self, script: &str) -> Migration {
            let file = self.write("build.gradle", script);
            super::migrate(&file, &self.path).unwrap()
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    const GROOVY: &str = r#"
plugins {
    id 'java'
    id 'application'
    id 'com.github.johnrengelman.shadow' version '8.1.1'
}

group = 'com.example'
version = '1.0.0'
sourceCompatibility = JavaVersion.VERSION_21

repositories {
    mavenCentral()
    maven { url 'https://nexus.example.com/repository/maven-public/' }
}

dependencies {
    implementation 'com.google.guava:guava:33.0.0-jre'
    api group: 'org.apache.commons', name: 'commons-lang3', version: '3.14.0'
    compileOnly 'org.projectlombok:lombok:1.18.30'
    annotationProcessor 'org.projectlombok:lombok:1.18.30'
    testImplementation 'org.junit.jupiter:junit-jupiter:5.10.2'
    implementation someVariable
}

application {
    mainClass = 'com.example.Main'
}
"#;

    #[test]
    fn the_declarative_subset_is_translated() {
        let dir = Dir::new("groovy");
        let m = dir.migrate(GROOVY).manifest;
        assert_eq!(m.version, "1.0.0");
        assert_eq!(m.java.source, Some(21));
        assert_eq!(m.main_class.as_deref(), Some("com.example.Main"));

        let deps: Vec<String> = m.dependencies.iter().map(|d| d.to_string()).collect();
        assert_eq!(
            deps,
            vec![
                "com.google.guava:guava:33.0.0-jre",
                "org.apache.commons:commons-lang3:3.14.0",
                "org.projectlombok:lombok:1.18.30",
            ]
        );
        assert_eq!(
            m.dev_dependencies[0].to_string(),
            "org.junit.jupiter:junit-jupiter:5.10.2"
        );
    }

    #[test]
    fn the_report_opens_by_saying_it_is_approximate() {
        let dir = Dir::new("preamble");
        let migration = dir.migrate(GROOVY);
        let preamble = migration.report.preamble.unwrap();
        assert!(preamble.contains("approximate"), "{preamble}");
        assert!(preamble.contains("review"), "{preamble}");
    }

    #[test]
    fn dependencies_built_from_variables_are_reported_not_guessed() {
        let dir = Dir::new("variables");
        let skipped = dir.migrate(GROOVY).report.not_migrated.join("\n");
        assert!(skipped.contains("someVariable"), "{skipped}");
        assert!(skipped.contains("without running Gradle"), "{skipped}");
    }

    #[test]
    fn unknown_plugins_are_reported() {
        let dir = Dir::new("unsupported");
        let script = GROOVY.replace("com.github.johnrengelman.shadow", "com.diffplug.spotless");
        let skipped = dir.migrate(&script).report.not_migrated.join("\n");
        assert!(skipped.contains("spotless"), "{skipped}");
        assert!(!skipped.contains("id 'java'"), "{skipped}");
    }

    #[test]
    fn formatter_and_checker_plugins_become_tasks() {
        let dir = Dir::new("checkers");
        dir.write("src/main/java/com/example/App.java", "");
        let migration = dir.migrate(
            "plugins {\n\
             \x20 id 'java'\n\
             \x20 id 'checkstyle'\n\
             \x20 id 'pmd'\n\
             \x20 id 'com.github.spotbugs' version '6.0.7'\n\
             \x20 id 'com.diffplug.spotless' version '6.25.0'\n\
             }\n\
             checkstyle { toolVersion = '10.12.0' }\n\
             pmd {\n  toolVersion = '7.2.0'\n  ruleSetFiles = files('config/pmd/rules.xml')\n}\n\
             spotless {\n  java {\n    googleJavaFormat('1.17.0').aosp()\n  }\n}\n",
        );
        let m = &migration.manifest;
        let names: Vec<&str> = m.tasks.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(
            names,
            ["format", "format-check", "checkstyle", "pmd", "spotbugs"]
        );
        assert_eq!(
            m.hooks.tasks(manifest::Hook::PostCompile),
            ["format-check", "checkstyle", "pmd", "spotbugs"]
        );
        let version = |task: &str| {
            m.tasks
                .iter()
                .find(|t| t.name == task)
                .unwrap()
                .dependencies[0]
                .version
                .clone()
        };
        assert_eq!(version("format"), "1.17.0");
        assert_eq!(version("checkstyle"), "10.12.0");
        assert_eq!(version("pmd"), "7.2.0");
        let args = |task: &str| -> Vec<String> {
            m.tasks
                .iter()
                .find(|t| t.name == task)
                .unwrap()
                .args
                .iter()
                .map(|a| a.raw.clone())
                .collect()
        };
        assert!(args("format-check").contains(&"--aosp".to_string()));
        assert_eq!(
            args("checkstyle"),
            ["-c", "config/checkstyle/checkstyle.xml", "src/main/java"],
            "Gradle's default configuration, and only the directories that exist"
        );
        assert!(args("pmd").contains(&"config/pmd/rules.xml".to_string()));

        let skipped = migration.report.not_migrated.join("\n");
        for id in ["spotless", "checkstyle", "pmd", "spotbugs"] {
            assert!(!skipped.contains(id), "{id}: {skipped}");
        }
        // The manifest it writes reads back.
        let text = m.render(None);
        let again = Manifest::parse(&text, &dir.path.join("jrs.toml"), &dir.path).unwrap();
        assert_eq!(again.tasks.len(), 5, "{text}");
    }

    #[test]
    fn shadow_jar_relocations_are_translated() {
        let dir = Dir::new("shadow");
        let migration = dir.migrate(&format!(
            "{GROOVY}\nshadowJar {{\n    mergeServiceFiles()\n    \
             relocate 'com.google.common', 'com.example.shaded.guava'\n    \
             relocate('org.slf4j', 'com.example.shaded.slf4j') {{ exclude 'org.slf4j.impl.*' }}\n    \
             relocate('org.apache', \"${{prefix}}.apache\") {{\n        \
             include 'org.apache.commons.**'\n    }}\n}}\n"
        ));
        let relocate = &migration.manifest.package.relocate;
        assert_eq!(
            relocate
                .iter()
                .map(|r| (r.from.as_str(), r.to.as_str(), r.exclude.clone()))
                .collect::<Vec<_>>(),
            [
                ("com.google.common", "com.example.shaded.guava", vec![]),
                (
                    "org.slf4j",
                    "com.example.shaded.slf4j",
                    vec!["org.slf4j.impl.*".to_string()]
                ),
            ]
        );
        let review = migration.report.needs_review.join("\n");
        assert!(
            review.contains("plugin `com.github.johnrengelman.shadow` — `jrs package --fat`"),
            "{review}"
        );
        assert!(review.contains("`org.apache` has `include`"), "{review}");
        let skipped = migration.report.not_migrated.join("\n");
        assert!(
            !skipped.contains("plugin `com.github.johnrengelman.shadow`"),
            "{skipped}"
        );
        assert!(skipped.contains("${prefix}.apache"), "{skipped}");
    }

    #[test]
    fn compile_only_and_annotation_processors_become_one_compile_only_entry() {
        let dir = Dir::new("processors");
        let migration = dir.migrate(GROOVY);
        let lombok = migration
            .manifest
            .dependencies
            .iter()
            .find(|d| d.artifact == "lombok")
            .unwrap();
        assert!(lombok.compile_only);
        assert_eq!(
            migration
                .manifest
                .dependencies
                .iter()
                .filter(|d| d.artifact == "lombok")
                .count(),
            1
        );
        assert_eq!(migration.manifest.java.javac_args, vec!["-proc:full"]);
        let review = migration.report.needs_review.join("\n");
        assert!(review.contains("annotation processors"), "{review}");
    }

    #[test]
    fn runtime_only_configurations_become_runtime_only() {
        let dir = Dir::new("runtime-only");
        let m = dir
            .migrate(
                "dependencies {\n    runtimeOnly 'org.postgresql:postgresql:42.7.3'\n    \
                 runtime 'ch.qos.logback:logback-classic:1.5.6'\n    \
                 compileOnly 'org.slf4j:slf4j-api:2.0.12'\n    \
                 runtimeOnly 'org.slf4j:slf4j-api:2.0.12'\n    \
                 testRuntimeOnly 'org.junit.platform:junit-platform-launcher:1.10.2'\n}\n",
            )
            .manifest;
        let d = &m.dependencies;
        assert_eq!(d.len(), 3);
        assert!(d[0].runtime_only && d[1].runtime_only);
        assert!(
            !d[2].compile_only && !d[2].runtime_only,
            "compileOnly plus runtimeOnly is a plain dependency"
        );
        assert!(!m.dev_dependencies[0].runtime_only);
    }

    #[test]
    fn the_osdetector_classifier_becomes_the_os_classifier() {
        let dir = Dir::new("osdetector");
        let m = dir
            .migrate(
                "dependencies {\n\
                 \x20 implementation \"io.netty:netty-tcnative-boringssl-static:2.0.69.Final:\
                 ${osdetector.classifier}\"\n\
                 \x20 implementation group: 'io.netty', name: 'netty-transport-native-epoll', \
                 version: '4.1.115.Final', classifier: osdetector.classifier\n\
                 }\n",
            )
            .manifest;
        let keys: Vec<String> = m.dependencies.iter().map(|d| d.key()).collect();
        assert_eq!(
            keys,
            vec![
                "io.netty:netty-tcnative-boringssl-static:{os-classifier}",
                "io.netty:netty-transport-native-epoll:{os-classifier}",
            ]
        );
    }

    #[test]
    fn classifiers_and_exclusions_are_read() {
        let dir = Dir::new("extras");
        let m = dir
            .migrate(
                "dependencies {\n\
                 \x20 implementation 'org.lwjgl:lwjgl:3.3.3:natives-linux'\n\
                 \x20 implementation group: 'io.netty', name: 'netty-transport-native-epoll', \
                 version: '4.1.100.Final', classifier: 'linux-x86_64'\n\
                 \x20 implementation('com.google.guava:guava:33.0.0-jre') {\n\
                 \x20   exclude group: 'com.google.code.findbugs', module: 'jsr305'\n\
                 \x20   exclude module: 'checker-qual'\n\
                 \x20 }\n\
                 \x20 implementation('g:solo:1.0') { transitive = false }\n\
                 \x20 implementation 'g:after:1.0'\n\
                 }\n",
            )
            .manifest;
        let keys: Vec<String> = m.dependencies.iter().map(|d| d.key()).collect();
        assert_eq!(
            keys,
            vec![
                "org.lwjgl:lwjgl:natives-linux",
                "io.netty:netty-transport-native-epoll:linux-x86_64",
                "com.google.guava:guava",
                "g:solo",
                "g:after",
            ]
        );
        let exclusions: Vec<String> = m.dependencies[2]
            .exclusions
            .iter()
            .map(|e| e.to_string())
            .collect();
        assert_eq!(
            exclusions,
            vec!["com.google.code.findbugs:jsr305", "*:checker-qual"]
        );
        assert_eq!(m.dependencies[3].exclusions[0].to_string(), "*:*");
        assert!(m.dependencies[4].exclusions.is_empty());
    }

    #[test]
    fn jvm_arguments_are_read_for_run_and_test() {
        let dir = Dir::new("jvm-args");
        let migration = dir.migrate(
            "application {\n  mainClass = 'x.Y'\n  applicationDefaultJvmArgs = ['-Xmx1g', '-Dmode=prod']\n}\n\
             tasks.test {\n  useJUnitPlatform()\n  jvmArgs '-Xmx256m'\n  \
             systemProperty 'env', 'test'\n}\n",
        );
        let m = &migration.manifest;
        assert_eq!(m.run.jvm_args, vec!["-Xmx1g", "-Dmode=prod"]);
        assert_eq!(m.test.jvm_args, vec!["-Xmx256m", "-Denv=test"]);

        let testng = dir.migrate("test {\n  useTestNG()\n}\n");
        assert!(
            testng
                .report
                .not_migrated
                .iter()
                .any(|s| s.contains("TestNG"))
        );
    }

    #[test]
    fn free_compiler_args_become_kotlinc_args_when_they_are_literals() {
        let dir = Dir::new("kotlinc-args");
        let plugin = "plugins {\n  kotlin(\"jvm\") version \"2.2.21\"\n}\n";
        for (body, expected) in [
            (
                "kotlin {\n  compilerOptions {\n    freeCompilerArgs.addAll(\"-Xjsr305=strict\", \
                 \"-Xcontext-parameters\")\n  }\n}\n",
                &["-Xjsr305=strict", "-Xcontext-parameters"][..],
            ),
            (
                "kotlin {\n  compilerOptions {\n    freeCompilerArgs.addAll(\n      \
                 \"-Xjsr305=strict\",\n      \"-Xcontext-parameters\"\n    )\n  }\n}\n",
                &["-Xjsr305=strict", "-Xcontext-parameters"][..],
            ),
            (
                "tasks.withType<KotlinCompile> {\n  kotlinOptions {\n    \
                 freeCompilerArgs += \"-Xjsr305=strict\"\n    jvmTarget = \"17\"\n  }\n}\n",
                &["-Xjsr305=strict"][..],
            ),
            (
                "tasks.withType<KotlinCompile> {\n  kotlinOptions {\n    \
                 freeCompilerArgs = freeCompilerArgs + listOf(\"-Xjsr305=strict\")\n  }\n}\n",
                &["-Xjsr305=strict"][..],
            ),
        ] {
            let migration = dir.migrate(&format!("{plugin}{body}"));
            let kotlin = &migration.manifest.languages[0];
            assert_eq!(kotlin.compiler_args, expected, "{body}");
            assert!(migration.report.not_migrated.is_empty(), "{body}");
        }

        let computed = dir.migrate(&format!(
            "{plugin}kotlin {{\n  compilerOptions {{\n    freeCompilerArgs.addAll(strictArgs)\n    \
             freeCompilerArgs.add(\"-Xopt-in=${{optIn}}\")\n  }}\n}}\n"
        ));
        assert!(computed.manifest.languages[0].compiler_args.is_empty());
        let skipped = computed.report.not_migrated.join("\n");
        assert_eq!(
            skipped.matches("not every argument is a literal").count(),
            2,
            "{skipped}"
        );
    }

    #[test]
    fn explicit_api_mode_becomes_main_kotlinc_args() {
        let dir = Dir::new("explicit-api");
        let plugin = "plugins {\n  kotlin(\"jvm\") version \"2.2.21\"\n}\n";
        let strict = &["-Xexplicit-api=strict"][..];
        let warning = &["-Xexplicit-api=warning"][..];
        for (body, expected) in [
            ("kotlin {\n  explicitApi()\n}\n", strict),
            ("kotlin { explicitApi() }\n", strict),
            ("kotlin {\n  explicitApiWarning()\n}\n", warning),
            (
                "kotlin {\n  explicitApi = ExplicitApiMode.Strict\n}\n",
                strict,
            ),
            ("kotlin { explicitApi = ExplicitApiMode.Strict }\n", strict),
            (
                "kotlin {\n  explicitApi = org.jetbrains.kotlin.gradle.dsl.ExplicitApiMode.Warning\n}\n",
                warning,
            ),
            (
                "kotlin {\n  explicitApi = ExplicitApiMode.Disabled\n}\n",
                &[][..],
            ),
            ("kotlin {\n  jvmToolchain(21)\n}\n", &[][..]),
        ] {
            let migration = dir.migrate(&format!("{plugin}{body}"));
            let kotlin = &migration.manifest.languages[0];
            assert_eq!(kotlin.main_compiler_args, expected, "{body}");
            assert!(
                kotlin.compiler_args.is_empty() && kotlin.test_compiler_args.is_empty(),
                "the tests are not in explicit API mode: {body}"
            );
            assert!(migration.report.not_migrated.is_empty(), "{body}");
        }

        let both = dir.migrate(&format!(
            "{plugin}kotlin {{\n  explicitApi()\n  compilerOptions {{\n    \
             freeCompilerArgs.add(\"-Xjsr305=strict\")\n  }}\n}}\n"
        ));
        let kotlin = &both.manifest.languages[0];
        assert_eq!(kotlin.compiler_args, ["-Xjsr305=strict"]);
        assert_eq!(kotlin.main_compiler_args, ["-Xexplicit-api=strict"]);
        let text = both.render_manifest();
        assert!(
            text.contains(
                "kotlinc-args = [\"-Xjsr305=strict\"]\n\
                 main-kotlinc-args = [\"-Xexplicit-api=strict\"]\n"
            ),
            "{text}"
        );
        let again = Manifest::parse(&text, &dir.path.join("jrs.toml"), &dir.path).unwrap();
        assert_eq!(again.languages, both.manifest.languages);

        let unpinned =
            dir.migrate("plugins {\n  kotlin(\"jvm\")\n}\nkotlin {\n  explicitApi()\n}\n");
        assert!(unpinned.manifest.languages.is_empty());
        let skipped = unpinned.report.not_migrated.join("\n");
        assert!(skipped.contains("-Xexplicit-api=strict"), "{skipped}");
    }

    #[test]
    fn max_parallel_forks_becomes_test_forks_unless_it_is_computed() {
        let dir = Dir::new("forks");
        for script in [
            "test {\n  maxParallelForks = 3\n}\n",
            "test {\n  maxParallelForks 3\n}\n",
            "tasks.withType<Test> {\n  maxParallelForks = 3\n}\n",
        ] {
            let migration = dir.migrate(script);
            assert_eq!(migration.manifest.test.forks, 3, "{script}");
            assert!(
                migration
                    .report
                    .migrated
                    .iter()
                    .any(|s| s == "test.forks = 3 (from maxParallelForks)"),
                "{script}"
            );
        }

        let computed = dir.migrate(
            "test {\n  maxParallelForks = Runtime.runtime.availableProcessors().intdiv(2) ?: 1\n  \
             forkEvery 100\n  maxParallelForksExtra = 2\n}\n",
        );
        assert_eq!(computed.manifest.test.forks, 0);
        let skipped = computed.report.not_migrated.join("\n");
        assert!(skipped.contains("its value is computed"), "{skipped}");
        assert!(
            skipped.contains("`forkEvery 100` — Gradle restarts a test JVM"),
            "{skipped}"
        );
        assert!(!skipped.contains("Extra"), "another setting: {skipped}");

        let one = dir.migrate("test {\n  maxParallelForks = 1\n}\n");
        assert_eq!(
            one.manifest.test.forks, 1,
            "one JVM asked for is kept: jrs would pick its own number"
        );
    }

    #[test]
    fn the_environment_and_working_directory_of_run_and_test_are_read() {
        let dir = Dir::new("jvm-env");
        let migration = dir.migrate(
            "dependencies {\n  testImplementation 'org.mockito:mockito-core:5.14.2'\n}\n\
             run {\n  workingDir = file('work')\n  environment 'APP_MODE', 'dev'\n  \
             environment 'APP_MODE', 'prod'\n  environment 'BRACES', '{x}'\n}\n\
             test {\n  jvmArgs \"-javaagent:${configurations.mockitoAgent.asPath}\", '-Xmx256m'\n  \
             environment 'TZ', 'UTC'\n  environment 'HOME_DIR', System.getProperty('user.home')\n  \
             environment 'JRS_MODE', 'x'\n  workingDir 'build/tmp'\n}\n",
        );
        let m = &migration.manifest;
        let env = |vars: &[(String, manifest::Template)]| -> Vec<(String, String)> {
            vars.iter()
                .map(|(k, v)| (k.clone(), v.raw.clone()))
                .collect()
        };
        assert_eq!(
            env(&m.run.env),
            [
                ("APP_MODE".to_string(), "prod".to_string()),
                ("BRACES".to_string(), "{{x}}".to_string()),
            ],
            "the last value wins, and braces stay literal"
        );
        assert_eq!(m.run.cwd.as_ref().unwrap().raw, "work");
        assert_eq!(env(&m.test.env), [("TZ".to_string(), "UTC".to_string())]);
        assert_eq!(
            m.test.java_agents,
            vec![crate::manifest::JavaAgent::Graph(Ga::new(
                "org.mockito",
                "mockito-core"
            ))]
        );
        assert_eq!(
            m.test.jvm_args,
            vec!["-Xmx256m"],
            "no path into Gradle's cache"
        );

        let skipped = migration.report.not_migrated.join("\n");
        assert!(skipped.contains("HOME_DIR"), "{skipped}");
        assert!(skipped.contains("JRS_MODE"), "{skipped}");
        assert!(skipped.contains("no `test.cwd`"), "{skipped}");

        // The manifest this writes is one jrs reads back the same.
        let again =
            Manifest::parse(&m.render(None), Path::new("/p/jrs.toml"), Path::new("/p")).unwrap();
        assert_eq!(again.run, m.run);
        assert_eq!(again.test, m.test);
    }

    #[test]
    fn the_kotlin_dsl_names_the_run_task_and_an_unknown_agent_is_reported() {
        let dir = Dir::new("jvm-env-kts");
        let migration = dir.migrate(
            "application {\n  applicationDefaultJvmArgs = listOf(\"-javaagent:/opt/otel.jar\", \"-Xmx1g\")\n}\n\
             tasks.named<JavaExec>(\"run\") {\n  workingDir = projectDir\n  environment(\"A\", \"b\")\n}\n\
             tasks.withType<Test> {\n  environment(mapOf(\"C\" to \"d\"))\n  jvmArgs(\"-javaagent:/opt/x.jar\")\n}\n",
        );
        let m = &migration.manifest;
        assert_eq!(m.run.cwd.as_ref().unwrap().raw, ".", "Gradle's default");
        assert_eq!(m.run.env.len(), 1);
        assert_eq!(m.run.jvm_args, vec!["-Xmx1g"]);
        assert!(m.run.java_agents.is_empty() && m.test.java_agents.is_empty());
        assert!(m.test.env.is_empty());
        let skipped = migration.report.not_migrated.join("\n");
        assert!(skipped.contains("-javaagent:/opt/otel.jar"), "{skipped}");
        assert!(skipped.contains("run.java-agents"), "{skipped}");
        assert!(skipped.contains("test.java-agents"), "{skipped}");
        assert!(skipped.contains("mapOf"), "{skipped}");
    }

    #[test]
    fn repositories_are_read_with_central_left_implicit() {
        let dir = Dir::new("repos");
        let m = dir.migrate(GROOVY).manifest;
        assert_eq!(m.repositories.len(), 2);
        assert_eq!(
            m.repositories[0].url,
            "https://nexus.example.com/repository/maven-public"
        );
        assert_eq!(m.repositories[0].name, "nexus");
        assert_eq!(m.repositories[1].url, manifest::CENTRAL_URL);
    }

    #[test]
    fn jar_attributes_are_read_in_the_kotlin_dsl() {
        let dir = Dir::new("jar-kts");
        let migration = dir.migrate(
            "version = \"1.0\"\n\ntasks.jar {\n    manifest {\n        \
             attributes(mapOf(\"Implementation-Title\" to \"kts\", \
             \"Implementation-Version\" to project.version))\n        \
             attributes[\"Automatic-Module-Name\"] = \"com.example.kts\"\n        \
             attributes(\"X-Commit\" to \"${gitCommit}\", \"X-Brace\" to \"a{b}\")\n    \
             }\n}\n",
        );
        let attributes: Vec<(&str, &str)> = migration
            .manifest
            .package
            .manifest
            .iter()
            .map(|(n, t)| (n.as_str(), t.raw.as_str()))
            .collect();
        assert_eq!(
            attributes,
            [
                ("Implementation-Title", "kts"),
                ("Implementation-Version", "{project.version}"),
                ("Automatic-Module-Name", "com.example.kts"),
                ("X-Brace", "a{{b}}"),
            ]
        );
        let skipped = migration.report.not_migrated.join("\n");
        assert!(
            skipped.contains("`X-Commit` — its value is computed"),
            "{skipped}"
        );
    }

    #[test]
    fn the_word_attributes_inside_a_string_is_not_a_call() {
        assert!(jar_attribute_pairs("description = 'no attributes(here)'\n").is_empty());
        assert_eq!(
            jar_attribute_pairs("attributes('A': 'x', 'B': version)"),
            [
                ("A".to_string(), "'x'".to_string()),
                ("B".to_string(), "version".to_string())
            ]
        );
    }

    #[test]
    fn the_kotlin_dsl_reads_the_same() {
        let dir = Dir::new("kts");
        let file = dir.write(
            "build.gradle.kts",
            r#"
version = "2.0.0"
java {
    toolchain {
        languageVersion.set(JavaLanguageVersion.of(17))
    }
}
dependencies {
    implementation("com.google.guava:guava:33.0.0-jre")
    testImplementation("org.junit.jupiter:junit-jupiter:5.10.2")
}
application {
    mainClass.set("com.example.Boot")
}
"#,
        );
        let m = super::migrate(&file, &dir.path).unwrap().manifest;
        assert_eq!(m.version, "2.0.0");
        assert_eq!(m.java.source, Some(17));
        assert_eq!(m.main_class.as_deref(), Some("com.example.Boot"));
        assert_eq!(m.dependencies.len(), 1);
        assert_eq!(m.dev_dependencies.len(), 1);
    }

    #[test]
    fn the_project_name_comes_from_settings_gradle() {
        let dir = Dir::new("settings");
        dir.write("settings.gradle", "rootProject.name = 'my-app'\n");
        assert_eq!(dir.migrate("version = '1.0'").manifest.name, "my-app");
    }

    #[test]
    fn multi_project_includes_are_listed() {
        let dir = Dir::new("includes");
        dir.write(
            "settings.gradle",
            "rootProject.name = 'root'\ninclude 'core', 'web'\n",
        );
        let skipped = dir.migrate("").report.not_migrated.join("\n");
        assert!(skipped.contains("core, web"), "{skipped}");
    }

    #[test]
    fn version_catalog_references_resolve() {
        let dir = Dir::new("catalog");
        dir.write(
            "gradle/libs.versions.toml",
            r#"
[versions]
guava = "33.0.0-jre"

[libraries]
guava = { module = "com.google.guava:guava", version.ref = "guava" }
commons-lang3 = { group = "org.apache.commons", name = "commons-lang3", version = "3.14.0" }
junit = "org.junit.jupiter:junit-jupiter:5.10.2"
"#,
        );
        let migration = dir.migrate(
            "dependencies {\n  implementation(libs.guava)\n  \
             implementation libs.commons.lang3\n  \
             testImplementation(libs.junit)\n  \
             implementation(libs.missing.alias)\n}\n",
        );
        let deps: Vec<String> = migration
            .manifest
            .dependencies
            .iter()
            .map(|d| d.to_string())
            .collect();
        assert_eq!(
            deps,
            vec![
                "com.google.guava:guava:33.0.0-jre",
                "org.apache.commons:commons-lang3:3.14.0",
            ]
        );
        assert_eq!(migration.manifest.dev_dependencies.len(), 1);

        let skipped = migration.report.not_migrated.join("\n");
        assert!(skipped.contains("missing.alias"), "{skipped}");
    }

    #[test]
    fn comments_do_not_become_dependencies() {
        let dir = Dir::new("comments");
        let m = dir
            .migrate(
                "dependencies {\n  // implementation 'commented:out:1.0'\n  \
                 /* implementation 'also:out:1.0' */\n  \
                 implementation 'real:dep:1.0'\n}\n",
            )
            .manifest;
        assert_eq!(m.dependencies.len(), 1);
        assert_eq!(m.dependencies[0].to_string(), "real:dep:1.0");
    }

    #[test]
    fn a_url_inside_a_comment_is_not_a_repository() {
        let dir = Dir::new("comment-url");
        let m = dir
            .migrate("repositories {\n  // maven { url 'https://old.example.com' }\n  mavenCentral()\n}\n")
            .manifest;
        assert_eq!(m.repositories.len(), 1);
        assert_eq!(m.repositories[0].url, manifest::CENTRAL_URL);
    }

    #[test]
    fn compiler_args_and_java_exec_jvm_args_are_carried_over() {
        let dir = Dir::new("compiler-args");
        let migration = dir.migrate(
            "tasks.withType(JavaCompile).configureEach {\n    \
             options.compilerArgs += ['--enable-preview', '-Xlint:unchecked']\n}\n\
             compileJava {\n    options.compilerArgs << '-Xlint:unchecked'\n}\n\
             tasks.withType(JavaExec).configureEach {\n    jvmArgs '--enable-preview'\n}\n\
             bootRun {\n    jvmArgs = ['-Xmx512m', '--enable-preview']\n}\n",
        );
        assert_eq!(
            migration.manifest.java.javac_args,
            ["--enable-preview", "-Xlint:unchecked"]
        );
        assert_eq!(
            migration.manifest.run.jvm_args,
            ["--enable-preview", "-Xmx512m"]
        );
    }

    #[test]
    fn a_computed_version_defaults_and_says_why() {
        let dir = Dir::new("computed-version");
        let migration =
            dir.migrate("version = project.hasProperty('version') ? project.version : gitTag()\n");
        assert_eq!(migration.manifest.version, "0.1.0");
        let review = migration.report.needs_review.join("\n");
        assert!(review.contains("is an expression"), "{review}");

        let dir = Dir::new("variable-version");
        let migration = dir.migrate("def v = '3.1.4'\nversion = v\n");
        assert_eq!(migration.manifest.version, "3.1.4");
    }

    #[test]
    fn a_missing_version_defaults_and_says_so() {
        let dir = Dir::new("no-version");
        let migration = dir.migrate("dependencies {\n}\n");
        assert_eq!(migration.manifest.version, "0.1.0");
        assert!(
            migration
                .report
                .needs_review
                .iter()
                .any(|r| r.contains("0.1.0")),
            "{:?}",
            migration.report.needs_review
        );
    }

    #[test]
    fn an_interpolated_coordinate_is_refused_rather_than_written_out() {
        assert_eq!(parse_gav("com.example:thing:1.0").unwrap().version, "1.0");
        assert_eq!(
            parse_gav("com.example:thing:1.0:tests")
                .unwrap()
                .classifier
                .as_deref(),
            Some("tests")
        );
        assert!(parse_gav("com.example:thing:1.0@jar").is_some());
        assert!(parse_gav("com.example:thing:1.0@aar").is_none());
        assert!(parse_gav("com.example:thing:$version").is_none());
        assert!(parse_gav("com.example:thing:${version}").is_none());

        let dir = Dir::new("interpolated");
        let migration = dir.migrate(
            "def v = System.getenv('V')\ndependencies {\n  implementation \"g:a:$v\"\n  \
             implementation 'g:b:$v'\n}\n",
        );
        assert!(migration.manifest.dependencies.is_empty());
        let skipped = migration.report.not_migrated.join("\n");
        assert!(
            skipped.contains("`implementation \"g:a:$v\"` — `v` is `System.getenv('V')`"),
            "{skipped}"
        );
        assert!(
            skipped.contains("`g:b:$v` is interpolated from a variable"),
            "a single-quoted Groovy string interpolates nothing: {skipped}"
        );
    }

    #[test]
    fn a_version_from_a_variable_is_written_into_the_dependency() {
        let dir = Dir::new("version-variable");
        dir.write("gradle.properties", "jacksonVersion=2.19.2\n");
        let migration = dir.migrate(
            "ext {\n  guavaVersion = '33.4.8-jre'\n}\n\
             dependencies {\n  implementation \"com.google.guava:guava:${guavaVersion}\"\n  \
             implementation \"com.fasterxml.jackson.core:jackson-databind:$jacksonVersion\"\n  \
             implementation(\"com.google.guava:guava-testlib:${project.guavaVersion}\") {\n    \
             exclude group: 'junit'\n  }\n}\n",
        );
        let deps: Vec<String> = migration
            .manifest
            .dependencies
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(
            deps,
            [
                "com.google.guava:guava:33.4.8-jre",
                "com.fasterxml.jackson.core:jackson-databind:2.19.2",
                "com.google.guava:guava-testlib:33.4.8-jre",
            ]
        );
        assert_eq!(migration.manifest.dependencies[2].exclusions.len(), 1);
        let review = migration.report.needs_review.join("\n");
        assert!(
            review.contains("guavaVersion = 33.4.8-jre → 2 dependencies"),
            "{review}"
        );
        assert!(
            review.contains("jacksonVersion = 2.19.2 → 1 dependency"),
            "{review}"
        );
        let skipped = migration.report.not_migrated.join("\n");
        assert!(
            !skipped.contains("ext"),
            "every variable in it was used: {skipped}"
        );
    }

    #[test]
    fn map_notation_never_writes_an_empty_version() {
        let dir = Dir::new("map-variable");
        let migration = dir.migrate(
            "def lombokVersion = '1.18.38'\n\
             dependencies {\n  compileOnly group: 'org.projectlombok', name: 'lombok', \
             version: lombokVersion\n  \
             implementation group: 'com.example', name: 'unset', version: unsetVersion\n  \
             implementation group: 'com.example', name: 'wrong', version: nope, classifier: 'x'\n}\n",
        );
        let m = &migration.manifest;
        assert_eq!(m.dependencies.len(), 1, "{:?}", m.dependencies);
        assert_eq!(
            m.dependencies[0].to_string(),
            "org.projectlombok:lombok:1.18.38"
        );
        let skipped = migration.report.not_migrated.join("\n");
        assert!(
            skipped.contains("`unsetVersion` is set neither"),
            "{skipped}"
        );
        assert!(skipped.contains("`nope` is set neither"), "{skipped}");
    }

    #[test]
    fn the_spring_boot_plugin_takes_its_version_from_the_buildscript_classpath() {
        let dir = Dir::new("boot-buildscript");
        let migration = dir.migrate(
            "buildscript {\n  ext {\n    springBootVersion = '3.5.4'\n  }\n  \
             dependencies {\n    \
             classpath(\"org.springframework.boot:spring-boot-gradle-plugin:${springBootVersion}\")\n  \
             }\n}\n\
             apply plugin: 'java'\napply plugin: 'org.springframework.boot'\n\
             apply plugin: 'io.spring.dependency-management'\n\
             application { mainClass = 'x.App' }\n",
        );
        let managed: Vec<String> = migration
            .manifest
            .managed
            .iter()
            .map(|m| format!("{}:{}", m.key(), m.version))
            .collect();
        assert_eq!(
            managed,
            ["org.springframework.boot:spring-boot-dependencies:3.5.4"]
        );
        let review = migration.report.needs_review.join("\n");
        assert!(
            review.contains("springBootVersion = 3.5.4 → plugin `org.springframework.boot`"),
            "{review}"
        );
        let skipped = migration.report.not_migrated.join("\n");
        assert!(!skipped.contains("no plugin system"), "{skipped}");
        assert!(!skipped.contains("ext"), "{skipped}");
    }

    #[test]
    fn java_versions_parse_in_every_spelling() {
        assert_eq!(java_version("21"), Some(21));
        assert_eq!(java_version("'1.8'"), Some(8));
        assert_eq!(java_version("JavaVersion.VERSION_21"), Some(21));
        assert_eq!(java_version("JavaVersion.VERSION_1_8"), Some(8));
        assert_eq!(java_version("whatever"), None);
    }

    #[test]
    fn blocks_are_brace_balanced() {
        let script = "dependencies {\n  a { nested }\n  b\n}\nafter\n";
        assert_eq!(
            block_lines(script, "dependencies"),
            vec!["  a { nested }", "  b"]
        );
    }

    #[test]
    fn quoted_literals_are_extracted_in_order() {
        assert_eq!(quoted("implementation 'a:b:c'"), vec!["a:b:c"]);
        assert_eq!(
            quoted(r#"group: "g", name: 'n'"#),
            vec!["g".to_string(), "n".to_string()]
        );
        assert!(quoted("no literals here").is_empty());
    }

    #[test]
    fn build_file_names_are_the_ones_detection_looks_for() {
        assert_eq!(build_file_names(), ["build.gradle", "build.gradle.kts"]);
    }

    #[test]
    fn the_groovy_dsl_names_kotlin_by_plugin_id() {
        let dir = Dir::new("kotlin-ids");
        let migration = dir.migrate(
            "plugins {\n  id 'org.jetbrains.kotlin.jvm' version '2.2.0'\n  \
             id 'org.jetbrains.kotlin.plugin.jpa' version '2.2.0'\n}\n\
             kotlin {\n  jvmToolchain {\n    languageVersion = JavaLanguageVersion.of(17)\n  }\n}\n\
             dependencies {\n  implementation 'org.jetbrains.kotlin:kotlin-stdlib:2.2.0'\n}\n",
        );
        let m = &migration.manifest;
        assert_eq!(m.language(Language::Kotlin).unwrap().version, "2.2.0");
        assert_eq!(m.java.jdk, Some(17));
        assert_eq!(
            m.java.source, None,
            "Kotlin's toolchain pins the JDK, not the release"
        );
        assert!(m.dependencies.is_empty(), "the stdlib is implied");
        assert_eq!(m.language(Language::Kotlin).unwrap().plugins, ["jpa"]);
        let skipped = migration.report.not_migrated.join("\n");
        assert!(!skipped.contains("plugin.jpa"), "{skipped}");
        assert!(!skipped.contains("no plugin system"), "{skipped}");
    }

    #[test]
    fn kotlin_modules_need_a_kotlin_version_jrs_can_use() {
        let dir = Dir::new("kotlin-old");
        let migration = dir.migrate(
            "plugins {\n  id(\"org.jetbrains.kotlin.jvm\") version \"1.9.24\"\n}\n\
             kotlin { jvmToolchain(21) }\n\
             dependencies {\n  implementation(kotlin(\"stdlib-jdk8\"))\n}\n",
        );
        let m = &migration.manifest;
        assert!(m.languages.is_empty());
        assert!(m.dependencies.is_empty());
        assert_eq!(m.java.jdk, Some(21), "one line is enough for jvmToolchain");
        let skipped = migration.report.not_migrated.join("\n");
        assert!(skipped.contains("Kotlin 2.0"), "{skipped}");
        assert!(skipped.contains("kotlin(\"stdlib-jdk8\")"), "{skipped}");
        let text = migration.render_manifest();
        Manifest::parse(&text, &dir.path.join("jrs.toml"), &dir.path).unwrap();
    }

    #[test]
    fn scala_and_groovy_take_their_librarys_version() {
        let dir = Dir::new("library-versions");
        let file = dir.write(
            "build.gradle.kts",
            "plugins {\n  scala\n}\n\
             dependencies {\n  implementation(\"org.scala-lang:scala-library:2.13.16\")\n}\n",
        );
        let scala = super::migrate(&file, &dir.path).unwrap();
        assert_eq!(
            scala.manifest.language(Language::Scala).unwrap().version,
            "2.13.16"
        );
        assert!(scala.manifest.dependencies.is_empty());

        let groovy = dir.migrate(
            "plugins {\n  id(\"groovy\")\n}\n\
             dependencies {\n  implementation 'org.codehaus.groovy:groovy:3.0.22'\n}\n",
        );
        assert!(groovy.manifest.languages.is_empty());
        assert_eq!(groovy.manifest.dependencies.len(), 1, "kept as it was");
        let skipped = groovy.report.not_migrated.join("\n");
        assert!(skipped.contains("org.apache.groovy"), "{skipped}");
    }

    #[test]
    fn plugin_lines_are_read_in_every_spelling() {
        let read = |line: &str| {
            let p = read_plugin(line, &Catalog::default(), &mut Variables::default()).unwrap();
            (p.id, p.version)
        };
        let some = |s: &str| Some(s.to_string());
        assert_eq!(
            read("kotlin(\"jvm\") version \"2.2.0\""),
            ("org.jetbrains.kotlin.jvm".into(), some("2.2.0"))
        );
        assert_eq!(
            read("id(\"x.y\").version(\"1.0\")"),
            ("x.y".into(), some("1.0"))
        );
        assert_eq!(read("id 'x.y' version '1.0'"), ("x.y".into(), some("1.0")));
        assert_eq!(read("`java-library`"), ("java-library".into(), None));
        assert_eq!(
            read("kotlin(\"jvm\") version kotlinVersion"),
            ("org.jetbrains.kotlin.jvm".into(), None)
        );
        assert!(
            read_plugin(
                "alias(libs.plugins.x)",
                &Catalog::default(),
                &mut Variables::default()
            )
            .is_none(),
            "an alias the catalog does not have"
        );
        let mut catalog = Catalog::default();
        catalog.plugins.insert(
            "kotlin-jvm".to_string(),
            ("org.jetbrains.kotlin.jvm".to_string(), some("2.4.20")),
        );
        let p = read_plugin(
            "alias(libs.plugins.kotlin.jvm)",
            &catalog,
            &mut Variables::default(),
        )
        .unwrap();
        assert_eq!(
            (p.id.as_str(), p.version),
            ("org.jetbrains.kotlin.jvm", some("2.4.20"))
        );
    }

    #[test]
    fn platforms_constraints_and_dependency_management_become_managed() {
        let dir = Dir::new("managed");
        let migration = dir.migrate(
            "plugins { id 'java' }\n\
             dependencyManagement {\n    \
                 imports { mavenBom 'org.springframework.cloud:spring-cloud-dependencies:2025.0.0' }\n    \
                 dependencies {\n        dependency 'com.google.guava:guava:33.0.0-jre'\n    }\n\
             }\n\
             dependencies {\n    \
                 implementation platform('io.micronaut.platform:micronaut-platform:4.5.0')\n    \
                 implementation(enforcedPlatform(\"com.fasterxml.jackson:jackson-bom:2.19.0\"))\n    \
                 implementation 'org.springframework.cloud:spring-cloud-starter-config'\n    \
                 constraints {\n        \
                     implementation 'org.slf4j:slf4j-api:2.0.17'\n        \
                     implementation('org.yaml:snakeyaml') { version { strictly '2.2' } }\n    \
                 }\n    \
                 constraints { runtimeOnly 'org.postgresql:postgresql:42.7.3' }\n\
             }\n",
        );
        let m = &migration.manifest;
        let managed: Vec<(String, bool)> = m
            .managed
            .iter()
            .map(|x| (format!("{}:{}", x.key(), x.version), x.bom))
            .collect();
        assert_eq!(
            managed,
            [
                (
                    "org.springframework.cloud:spring-cloud-dependencies:2025.0.0".to_string(),
                    true
                ),
                ("com.google.guava:guava:33.0.0-jre".to_string(), false),
                (
                    "io.micronaut.platform:micronaut-platform:4.5.0".to_string(),
                    true
                ),
                ("com.fasterxml.jackson:jackson-bom:2.19.0".to_string(), true),
                ("org.slf4j:slf4j-api:2.0.17".to_string(), false),
                ("org.postgresql:postgresql:42.7.3".to_string(), false),
            ]
        );
        // Platforms and constraints are not dependencies.
        assert_eq!(m.dependencies.len(), 1, "{:?}", m.dependencies);
        assert!(m.dependencies[0].is_managed());
        let review = migration.report.needs_review.join("\n");
        assert!(review.contains("enforcedPlatform"), "{review}");
        let skipped = migration.report.not_migrated.join("\n");
        assert!(skipped.contains("snakeyaml"), "{skipped}");
        let text = migration.render_manifest();
        Manifest::parse(&text, &dir.path.join("jrs.toml"), &dir.path).unwrap();
    }

    #[test]
    fn a_dependency_without_a_version_needs_something_to_manage_it() {
        let dir = Dir::new("versionless");
        let migration = dir.migrate(
            "dependencies {\n    implementation 'org.example:lib'\n    \
             implementation group: 'org.example', name: 'other'\n}\n",
        );
        assert!(migration.manifest.dependencies.is_empty());
        let skipped = migration.report.not_migrated.join("\n");
        assert_eq!(
            skipped
                .matches("has no version, and nothing in the build manages one")
                .count(),
            2,
            "{skipped}"
        );
    }

    #[test]
    fn the_ktor_plugin_needs_a_version_to_bring_its_bom() {
        let dir = Dir::new("ktor-no-version");
        let migration = dir.migrate(
            "plugins {\n    id 'org.jetbrains.kotlin.jvm' version '2.2.0'\n    \
             id 'io.ktor.plugin'\n}\n\
             dependencies {\n    implementation 'io.ktor:ktor-server-core'\n}\n",
        );
        assert!(migration.manifest.managed.is_empty());
        assert!(migration.manifest.dependencies.is_empty());
        let skipped = migration.report.not_migrated.join("\n");
        assert!(skipped.contains("Ktor's BOM was not added"), "{skipped}");
        assert!(
            skipped.contains("nothing in the build manages one"),
            "{skipped}"
        );
        assert!(!skipped.contains("no plugin system"), "{skipped}");
    }

    #[test]
    fn the_spring_boot_plugin_needs_a_version_to_bring_its_bom() {
        let dir = Dir::new("boot-no-version");
        dir.write(
            "src/main/kotlin/com/example/App.kt",
            "package com.example\n\n@SpringBootApplication\nclass App\n",
        );
        let migration = dir.migrate(
            "plugins {\n    id 'org.springframework.boot'\n    \
             id 'io.spring.dependency-management'\n    \
             id 'org.jetbrains.kotlin.jvm' version '2.4.20'\n}\n",
        );
        let m = &migration.manifest;
        assert!(m.managed.is_empty());
        assert_eq!(m.java.javac_args, vec!["-parameters"]);
        assert_eq!(
            m.main_class.as_deref(),
            Some("com.example.AppKt"),
            "Kotlin's main function compiles into <File>Kt"
        );
        let skipped = migration.report.not_migrated.join("\n");
        assert!(
            skipped.contains("Spring Boot's BOM was not added"),
            "{skipped}"
        );
        assert!(!skipped.contains("no plugin system"), "{skipped}");
    }
}
