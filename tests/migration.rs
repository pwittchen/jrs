//! Migration fixtures, each paired with the manifest it must produce.
//!
//! The comparison is exact, so a change in translation shows up as a diff in a
//! reviewable file rather than as a changed assertion (SPEC §11.5). The version
//! header is checked separately: it carries the jrs version, which would make the
//! fixture stale on every release.

mod common;

use std::path::{Path, PathBuf};

use common::{FixtureRepo, Scratch, copy_dir, fixtures};
use jrs::manifest::Manifest;
use jrs::migrate::{self, Migration, Source};
use jrs::resolve::{self, Classpath};

fn migrate_fixture(name: &str) -> (Migration, PathBuf) {
    let dir = fixtures().join("migrate").join(name);
    (migrate::plan(&dir, None).unwrap(), dir)
}

fn expected(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("expected-jrs.toml")).unwrap()
}

#[test]
fn the_maven_fixture_translates_exactly() {
    let (migration, dir) = migrate_fixture("maven");
    assert_eq!(migration.source, Source::Maven);
    assert_eq!(migration.manifest.render(None), expected(&dir));
}

#[test]
fn the_gradle_fixture_translates_exactly() {
    let (migration, dir) = migrate_fixture("gradle");
    assert_eq!(migration.source, Source::Gradle);
    assert_eq!(migration.manifest.render(None), expected(&dir));
}

/// The long form in use: classifiers, exclusions, compile-only, a test-jar,
/// annotation processors and the test JVM's arguments.
#[test]
fn the_maven_extras_fixture_translates_exactly() {
    let (migration, dir) = migrate_fixture("maven-extras");
    assert_eq!(migration.manifest.render(None), expected(&dir));

    assert!(
        migration.report.not_migrated.is_empty(),
        "{:?}",
        migration.report.not_migrated
    );
    let review = migration.report.needs_review.join("\n");
    assert!(
        review.contains("legacy-native` = lib/native.jar, compile-only"),
        "{review}"
    );
    assert!(review.contains("annotation processors"), "{review}");
}

/// `proguard-maven-plugin` → `[obfuscate]`: its `<proguardVersion>` pins
/// ProGuard, its `<options>` pass through, and nothing is left unmigrated.
#[test]
fn the_maven_proguard_fixture_translates_exactly() {
    let (migration, dir) = migrate_fixture("maven-proguard");
    assert_eq!(migration.source, Source::Maven);
    assert_eq!(migration.manifest.render(None), expected(&dir));
    assert!(
        migration.report.not_migrated.is_empty(),
        "{:?}",
        migration.report.not_migrated
    );
    assert!(
        migration
            .report
            .migrated
            .iter()
            .any(|m| m == "obfuscate.version = 7.6.1"),
        "{:?}",
        migration.report.migrated
    );
}

/// The Guardsquare Gradle plugin: its version pins ProGuard, and the
/// `proguard { }` task's rules are flagged for review since jrs cannot read them.
#[test]
fn the_gradle_proguard_fixture_translates_exactly() {
    let (migration, dir) = migrate_fixture("gradle-proguard");
    assert_eq!(migration.source, Source::Gradle);
    assert_eq!(migration.manifest.render(None), expected(&dir));
    let review = migration.report.needs_review.join("\n");
    assert!(
        review.contains("com.guardsquare.proguard") && review.contains("proguard { }"),
        "{review}"
    );
}

/// `maven-shade-plugin` → `[package.relocate]`: each relocation, its
/// exclusions in jrs's form, and a note that `jrs package --fat` builds the
/// shaded jar.
#[test]
fn the_maven_shade_fixture_translates_exactly() {
    let (migration, dir) = migrate_fixture("maven-shade");
    assert_eq!(migration.source, Source::Maven);
    assert_eq!(migration.manifest.render(None), expected(&dir));
    assert!(
        migration.report.not_migrated.is_empty(),
        "{:?}",
        migration.report.not_migrated
    );
    let review = migration.report.needs_review.join("\n");
    assert!(review.contains("`jrs package --fat`"), "{review}");
}

/// The Shadow plugin in the Kotlin DSL: `tasks.shadowJar`'s `relocate` calls,
/// a closure's `exclude` calls with them, and the plugin itself understood.
#[test]
fn the_gradle_shadow_fixture_translates_exactly() {
    let (migration, dir) = migrate_fixture("gradle-shadow");
    assert_eq!(migration.source, Source::Gradle);
    assert_eq!(migration.manifest.render(None), expected(&dir));
    assert!(
        migration.report.not_migrated.is_empty(),
        "{:?}",
        migration.report.not_migrated
    );
    let review = migration.report.needs_review.join("\n");
    assert!(
        review.contains("plugin `com.gradleup.shadow` — `jrs package --fat`"),
        "{review}"
    );
}

/// start.spring.io's Gradle builds, in both DSLs, taken unchanged: the Boot
/// plugins become Boot's BOM in [managed], the starters stay versionless, and
/// the @SpringBootApplication class is the main class.
#[test]
fn the_spring_boot_gradle_fixtures_translate_exactly() {
    for name in ["spring-boot-gradle", "spring-boot-kts"] {
        let (migration, dir) = migrate_fixture(name);
        assert_eq!(migration.source, Source::Gradle);
        assert_eq!(migration.manifest.render(None), expected(&dir), "{name}");
        assert!(
            migration.report.not_migrated.is_empty(),
            "{name}: {:?}",
            migration.report.not_migrated
        );
        let migrated = migration.report.migrated.join("\n");
        assert!(
            migrated.contains("spring-boot-dependencies = 4.1.1, a BOM"),
            "{migrated}"
        );
        assert!(
            migrated.contains("(the @SpringBootApplication class)"),
            "{migrated}"
        );
        let review = migration.report.needs_review.join("\n");
        assert!(review.contains("`jrs package --fat`"), "{review}");
    }
}

/// The Ktor plugin brings `io.ktor:ktor-bom` at its own version, so the
/// versionless Ktor dependencies, test ones included, are kept as `{}`; one
/// written with a version keeps it.
#[test]
fn the_ktor_gradle_fixture_translates_exactly() {
    let (migration, dir) = migrate_fixture("ktor-gradle");
    assert_eq!(migration.manifest.render(None), expected(&dir));
    assert!(
        migration.report.not_migrated.is_empty(),
        "{:?}",
        migration.report.not_migrated
    );
    let review = migration.report.needs_review.join("\n");
    assert!(review.contains("`buildFatJar`"), "{review}");
}

/// maven-checkstyle-plugin configured in an execution, as spring-petclinic
/// does: its configuration, `<propertyExpansion>`, the plugin's other
/// dependency and a whole-tree scan with Ant excludes all reach the task.
#[test]
fn the_maven_checkstyle_execution_fixture_translates_exactly() {
    let (migration, dir) = migrate_fixture("maven-checkstyle-execution");
    assert_eq!(migration.manifest.render(None), expected(&dir));
    assert!(
        migration.report.not_migrated.is_empty(),
        "{:?}",
        migration.report.not_migrated
    );
    let migrated = migration.report.migrated.join("\n");
    assert!(
        migrated.contains("execution `nohttp-checkstyle-validation` → Checkstyle task"),
        "{migrated}"
    );
}

/// The checkstyle plugin with a configuration directory, which Gradle
/// exposes as `config_loc`, `configProperties`, and the `checkstyle`
/// configuration's jars; nohttp's plugin puts its check beside them.
#[test]
fn the_gradle_checkstyle_fixture_translates_exactly() {
    let (migration, dir) = migrate_fixture("gradle-checkstyle");
    assert_eq!(migration.manifest.render(None), expected(&dir));
    let skipped = migration.report.not_migrated.join("\n");
    assert!(
        skipped.contains("plugin `io.spring.nohttp` — its `checkstyleNohttp` task"),
        "{skipped}"
    );
    assert!(!skipped.contains("no plugin system"), "{skipped}");
    assert_eq!(migration.report.not_migrated.len(), 1, "{skipped}");
}

/// openapi-generator-maven-plugin as spring-petclinic-rest runs it: a
/// pre-compile task over the generator's CLI, writing where the plugin does,
/// whose tree `build-helper-maven-plugin` adds and javac then compiles.
#[test]
fn the_maven_openapi_fixture_translates_exactly() {
    let (migration, dir) = migrate_fixture("maven-openapi");
    assert_eq!(migration.manifest.render(None), expected(&dir));
    assert!(
        migration.report.not_migrated.is_empty(),
        "{:?}",
        migration.report.not_migrated
    );
    let migrated = migration.report.migrated.join("\n");
    assert!(
        migrated.contains("plugin build-helper-maven-plugin — its add-source"),
        "{migrated}"
    );
}

/// start.spring.io's Maven build: the starter parent stands for Boot's BOM.
#[test]
fn the_spring_boot_maven_fixture_translates_exactly() {
    let (migration, dir) = migrate_fixture("spring-boot-maven");
    assert_eq!(migration.manifest.render(None), expected(&dir));
    assert!(
        migration.report.not_migrated.is_empty(),
        "{:?}",
        migration.report.not_migrated
    );
    let migrated = migration.report.migrated.join("\n");
    assert!(
        migrated.contains("(from <parent> spring-boot-starter-parent)"),
        "{migrated}"
    );
    assert!(migrated.contains("from java.version"), "{migrated}");
}

/// exec-maven-plugin executions as tasks and hooks, `<dependencyManagement>`
/// as [managed], and a system-scoped jar as a local one. The jar is made here,
/// as an empty file, since nothing binary is committed.
#[test]
fn the_maven_exec_fixture_translates_exactly() {
    let scratch = Scratch::new("migrate-maven-exec");
    let dir = scratch.join("project");
    copy_dir(&fixtures().join("migrate/maven-exec"), &dir);
    scratch.write("project/lib/native.jar", "");

    let migration = migrate::plan(&dir, None).unwrap();
    assert_eq!(migration.manifest.render(None), expected(&dir));
    let parsed =
        Manifest::parse(&migration.render_manifest(), &dir.join("jrs.toml"), &dir).unwrap();
    assert!(parsed.warnings.is_empty(), "{:?}", parsed.warnings);

    let migrated = migration.report.migrated.join("\n");
    assert!(
        migrated.contains("`generate-parser` → [tasks.generate-parser], run by hooks.pre-compile"),
        "{migrated}"
    );
    assert!(
        migrated.contains("1 version from <dependencyManagement>"),
        "{migrated}"
    );
    let review = migration.report.needs_review.join("\n");
    assert!(
        review.contains("[tasks.generate-parser] — if it generates sources"),
        "{review}"
    );
    assert!(!review.contains("not there yet"), "{review}");
    let skipped = migration.report.not_migrated.join("\n");
    assert!(
        skipped.contains("`publish-docs` — its phase `deploy`"),
        "{skipped}"
    );
    assert!(skipped.contains("`start-db` — <async>"), "{skipped}");
    assert!(skipped.contains("com.sun:tools"), "{skipped}");
}

/// The Kotlin DSL, with exclusion closures, `isTransitive = false`, a classified
/// coordinate, compile-only, and JVM arguments for both run and test.
#[test]
fn the_gradle_kotlin_fixture_translates_exactly() {
    let (migration, dir) = migrate_fixture("gradle-kts");
    assert_eq!(migration.source, Source::Gradle);
    assert_eq!(migration.manifest.render(None), expected(&dir));

    let review = migration.report.needs_review.join("\n");
    assert!(
        review.contains("JDK 17 does not accept"),
        "a Java 17 project must not get -proc:full: {review}"
    );
    // `$heap` is a literal and resolves; `$isDevelopment` is computed, so its
    // argument is reported, never copied as a template.
    let skipped = migration.report.not_migrated.join("\n");
    assert!(
        skipped.contains("\"-Dio.ktor.development=$isDevelopment\"")
            && skipped.contains("the argument was left out"),
        "{skipped}"
    );
}

/// kotlin-maven-plugin at `${kotlin.version}`: the stdlib it implies is left
/// out, `<jvmTarget>` becomes java.source, `src/main/kotlin` stays Kotlin's
/// own root, and the Spring compiler plugin goes into `[kotlin] plugins`.
#[test]
fn the_maven_kotlin_fixture_translates_exactly() {
    let (migration, dir) = migrate_fixture("maven-kotlin");
    assert_eq!(migration.source, Source::Maven);
    assert_eq!(migration.manifest.render(None), expected(&dir));

    let migrated = migration.report.migrated.join("\n");
    assert!(migrated.contains("[kotlin] version = 2.2.0"), "{migrated}");
    assert!(
        migrated.contains("org.jetbrains.kotlin:kotlin-stdlib:2.2.0 — left out"),
        "{migrated}"
    );
    assert!(migrated.contains("<jvmTarget>"), "{migrated}");
    assert!(
        migrated.contains("src/main/kotlin is [kotlin]'s own root"),
        "{migrated}"
    );

    assert!(
        migrated.contains("[kotlin] plugins += \"spring\" (from kotlin-maven-plugin"),
        "{migrated}"
    );
    let skipped = migration.report.not_migrated.join("\n");
    assert!(!skipped.contains("spring"), "{skipped}");
    assert!(!skipped.contains("no plugin system"), "{skipped}");
}

/// scala-maven-plugin's `<scalaVersion>`, with the Scala 3 library it implies
/// declared by hand beside it.
#[test]
fn the_maven_scala_fixture_translates_exactly() {
    let (migration, dir) = migrate_fixture("maven-scala");
    assert_eq!(migration.manifest.render(None), expected(&dir));

    let migrated = migration.report.migrated.join("\n");
    assert!(migrated.contains("[scala] version = 3.7.1"), "{migrated}");
    assert!(
        migrated.contains("org.scala-lang:scala3-library_3:3.7.1 — left out"),
        "{migrated}"
    );
    let skipped = migration.report.not_migrated.join("\n");
    assert!(!skipped.contains("no plugin system"), "{skipped}");
}

/// `kotlin("jvm")`, `kotlin("...")` modules, `jvmToolchain` and a Kotlin
/// compiler plugin, in the Kotlin DSL.
#[test]
fn the_gradle_kotlin_language_fixture_translates_exactly() {
    let (migration, dir) = migrate_fixture("gradle-kotlin");
    assert_eq!(migration.source, Source::Gradle);
    assert_eq!(migration.manifest.render(None), expected(&dir));

    let migrated = migration.report.migrated.join("\n");
    assert!(migrated.contains("java.jdk = 21"), "{migrated}");
    assert!(
        migrated.contains("org.jetbrains.kotlin:kotlin-stdlib:2.2.0 — left out"),
        "{migrated}"
    );
    let review = migration.report.needs_review.join("\n");
    assert!(review.contains("kotlin-test-junit5"), "{review}");
    assert!(review.contains("capability"), "{review}");

    assert!(
        migrated.contains(
            "[kotlin] plugins += \"spring\" (from plugin `org.jetbrains.kotlin.plugin.spring`)"
        ),
        "{migrated}"
    );
    let skipped = migration.report.not_migrated.join("\n");
    assert!(!skipped.contains("plugin.spring"), "{skipped}");
    assert!(!skipped.contains("no plugin system"), "{skipped}");
}

/// A Kotlin build as a version catalog writes it, that generates code: the
/// catalog's bundles and plugin aliases, a Kotlin compiler plugin, `force`,
/// test environment values that are numbers, variables and a random port,
/// the OpenAPI Generator's task as its CLI, two tasks of Gradle code left to
/// the wrapper, and the `sourceSets` directories they write.
#[test]
fn the_gradle_generated_code_fixture_translates_exactly() {
    let (migration, dir) = migrate_fixture("gradle-generated");
    assert_eq!(migration.source, Source::Gradle);
    assert_eq!(migration.manifest.render(None), expected(&dir));

    let migrated = migration.report.migrated.join("\n");
    assert!(
        migrated.contains("`implementation libs.bundles.main` — 2 libraries"),
        "{migrated}"
    );
    assert!(
        migrated.contains("task `generateUrls` → run by Gradle, in [tasks.gradle]"),
        "{migrated}"
    );
    assert!(
        migrated.contains("task `openApiGenerate` → [tasks.open-api-generate]"),
        "{migrated}"
    );
    let review = migration.report.needs_review.join("\n");
    assert!(
        review.contains("project.target-dir = \"build\""),
        "{review}"
    );
    assert!(review.contains("Gradle picked a random port"), "{review}");
    assert!(
        migration.report.not_migrated.is_empty(),
        "{:?}",
        migration.report.not_migrated
    );
}

/// Groovy for Spock tests only: the version comes from the test dependency,
/// and that dependency stays, since it is what keeps Groovy off the runtime.
#[test]
fn the_gradle_groovy_fixture_translates_exactly() {
    let (migration, dir) = migrate_fixture("gradle-groovy");
    assert_eq!(migration.manifest.render(None), expected(&dir));

    let migrated = migration.report.migrated.join("\n");
    assert!(migrated.contains("[groovy] version = 4.0.27"), "{migrated}");
    assert!(!migrated.contains("left out"), "{migrated}");
    let skipped = migration.report.not_migrated.join("\n");
    assert!(!skipped.contains("no plugin system"), "{skipped}");
}

/// Exec, JavaExec and aggregate tasks become [tasks]; `compileJava.dependsOn`
/// and `jar.finalizedBy` become hooks; the rest is reported, task by task.
#[test]
fn the_gradle_tasks_fixture_translates_exactly() {
    let (migration, dir) = migrate_fixture("gradle-tasks");
    assert_eq!(migration.manifest.render(None), expected(&dir));

    let skipped = migration.report.not_migrated.join("\n");
    assert!(
        skipped.contains("task `printVersion` — `doLast { }`"),
        "{skipped}"
    );
    assert!(
        skipped.contains("task `copyDocs` — its type `Copy`"),
        "{skipped}"
    );
    assert!(
        skipped.contains("task `deploy` — it depends on `copyDocs`"),
        "{skipped}"
    );
    assert!(
        skipped.contains("`build.dependsOn 'printVersion'`"),
        "{skipped}"
    );

    let review = migration.report.needs_review.join("\n");
    assert!(review.contains("Gradle's output directory"), "{review}");
    assert!(review.contains("`jrs task checksum` alone"), "{review}");
}

/// `environment` and `workingDir` on Gradle's `run` and `test`, and Mockito's
/// agent recipe, become `run.env`, `run.cwd`, `test.env` and
/// `test.java-agents`; what is not a literal is reported.
#[test]
fn the_gradle_environment_fixture_translates_exactly() {
    let (migration, dir) = migrate_fixture("gradle-env");
    assert_eq!(migration.manifest.render(None), expected(&dir));

    let skipped = migration.report.not_migrated.join("\n");
    assert!(skipped.contains("HOME_DIR"), "{skipped}");
    let migrated = migration.report.migrated.join("\n");
    assert!(migrated.contains("test.java-agents"), "{migrated}");
    assert!(migrated.contains("run.cwd"), "{migrated}");
}

/// `jar { manifest { attributes(...) } }`: literal values and the project's
/// version carried over in order, `Main-Class` as the main class, and what
/// cannot be — a computed value, an attribute jrs writes, `withSourcesJar()` —
/// reported.
#[test]
fn the_gradle_jar_fixture_translates_exactly() {
    let (migration, dir) = migrate_fixture("gradle-jar");
    assert_eq!(migration.manifest.render(None), expected(&dir));

    let skipped = migration.report.not_migrated.join("\n");
    assert!(
        skipped.contains("`Built-By` — its value is computed"),
        "{skipped}"
    );
    assert!(skipped.contains("`Class-Path` belongs to jrs"), "{skipped}");
    assert!(skipped.contains("`jrs package --sources`"), "{skipped}");
    assert!(skipped.contains("`jrs package --javadoc`"), "{skipped}");
    let migrated = migration.report.migrated.join("\n");
    assert!(
        migrated.contains("project.main-class = com.example.JarDemo (from the jar manifest)"),
        "{migrated}"
    );
}

/// `processResources { filesMatching(...) { expand(...) } }` as `[resources]`,
/// and a version Gradle computes defaulted and reported rather than read off
/// the first string literal on its line.
#[test]
fn the_gradle_resources_fixture_translates_exactly() {
    let (migration, dir) = migrate_fixture("gradle-resources");
    assert_eq!(migration.manifest.render(None), expected(&dir));

    let review = migration.report.needs_review.join("\n");
    assert!(
        review.contains("project.version — `project.hasProperty('version')"),
        "{review}"
    );
    assert!(review.contains("`expand(project.properties)`"), "{review}");
    let skipped = migration.report.not_migrated.join("\n");
    assert!(skipped.contains("`expand` property `built`"), "{skipped}");
    assert!(skipped.contains("filter { line"), "{skipped}");
}

/// A `Test` task over a source set of its own as `[test.suites]`, with what
/// `tasks.withType(Test)` sets and its own flags but not the `test` task's;
/// `build.dependsOn` and `bootRun.dependsOn` as one `pre-compile` hook; and
/// the `jacoco` plugin as `test.jacoco-version`.
#[test]
fn the_gradle_suites_fixture_translates_exactly() {
    let (migration, dir) = migrate_fixture("gradle-suites");
    assert_eq!(migration.manifest.render(None), expected(&dir));

    let migrated = migration.report.migrated.join("\n");
    assert!(
        migrated.contains("task `integrationTest` → [test.suites.integration-test]"),
        "{migrated}"
    );
    assert!(
        migrated.contains("already runs in hooks.pre-compile, which `jrs run` goes through"),
        "{migrated}"
    );
    assert!(
        migrated.contains(
            "org.testcontainers:testcontainers (integrationImplementation, test suite \
             `integration-test`)"
        ),
        "{migrated}"
    );
    assert!(
        migrated.contains(
            "org.postgresql:postgresql (integrationRuntimeOnly, test suite `integration-test`)"
        ),
        "{migrated}"
    );
    let parsed =
        Manifest::parse(&migration.render_manifest(), &dir.join("jrs.toml"), &dir).unwrap();
    assert!(parsed.warnings.is_empty(), "{:?}", parsed.warnings);
    assert_eq!(
        parsed.test.suites[0].dependencies.len(),
        2,
        "the suite's libraries are its own, not the dev-dependencies"
    );
    assert_eq!(parsed.dev_dependencies.len(), 1);
    let skipped = migration.report.not_migrated.join("\n");
    assert!(!skipped.contains("integrationTest"), "{skipped}");
    assert!(!skipped.contains("sourceSets"), "{skipped}");
    assert!(!skipped.contains("plugin `jacoco`"), "{skipped}");
    assert!(
        skipped.contains("`jrs test --coverage` writes the JaCoCo report"),
        "{skipped}"
    );
    let review = migration.report.needs_review.join("\n");
    assert_eq!(
        review.matches("hooks.pre-compile runs").count(),
        1,
        "{review}"
    );
}

/// `files()` and `fileTree()` as local jars, `runtimeOnly`, and `content` /
/// `exclusiveContent` as `groups`. The jars are made here, as empty files,
/// since migration only lists them and nothing binary is committed.
#[test]
fn the_gradle_local_fixture_translates_exactly() {
    let scratch = Scratch::new("migrate-gradle-local");
    let dir = scratch.join("project");
    copy_dir(&fixtures().join("migrate/gradle-local"), &dir);
    for file in [
        "libs/ojdbc11.jar",
        "libs/vendor-api.jar",
        "drivers/h2-extra.jar",
        "drivers/mysql-connector.jar",
        "drivers/README.txt",
        "test-libs/fixtures.jar",
    ] {
        scratch.write(&format!("project/{file}"), "");
    }

    let migration = migrate::plan(&dir, None).unwrap();
    assert_eq!(migration.manifest.render(None), expected(&dir));
    let parsed =
        Manifest::parse(&migration.render_manifest(), &dir.join("jrs.toml"), &dir).unwrap();
    assert!(parsed.warnings.is_empty(), "{:?}", parsed.warnings);

    let review = migration.report.needs_review.join("\n");
    assert!(
        review.contains("expanded to the 2 jars in drivers/"),
        "{review}"
    );
    assert!(review.contains("repository `acme`"), "{review}");
    assert!(
        !review.contains("jitpack"),
        "exclusiveContent is exact: {review}"
    );
    let migrated = migration.report.migrated.join("\n");
    assert!(
        migrated.contains("org.slf4j:slf4j-api (runtimeOnly, merged"),
        "{migrated}"
    );
    assert!(
        migration.report.not_migrated.is_empty(),
        "{:?}",
        migration.report.not_migrated
    );
}

/// start.spring.io's Kotlin build, taken unchanged: Boot's BOM, the
/// `freeCompilerArgs` as kotlinc's, `DemoApplicationKt` as the main class —
/// and the `spring` compiler plugin in `[kotlin] plugins`, since without it
/// Spring cannot proxy Kotlin's final classes (JVM_LANGUAGES.md §14.2).
#[test]
fn the_spring_boot_kotlin_fixture_translates_exactly() {
    let (migration, dir) = migrate_fixture("spring-boot-kotlin");
    assert_eq!(migration.manifest.render(None), expected(&dir));

    let migrated = migration.report.migrated.join("\n");
    // The Kotlin plugin's version, not the one Spring Boot's BOM manages.
    assert!(
        migrated.contains("org.jetbrains.kotlin:kotlin-reflect at [kotlin]'s version, 2.2.21"),
        "{migrated}"
    );
    assert!(
        migrated.contains(
            "project.main-class = com.example.demo.DemoApplicationKt (the @SpringBootApplication \
             class)"
        ),
        "{migrated}"
    );
    assert!(
        migrated.contains("[kotlin] kotlinc-args = [\"-Xjsr305=strict\""),
        "{migrated}"
    );
    assert!(
        migrated.contains("[kotlin] plugins += \"spring\""),
        "{migrated}"
    );
    let skipped = &migration.report.not_migrated;
    assert!(skipped.is_empty(), "{skipped:?}");
}

/// `maxParallelForks` becomes `test.forks`; `forkEvery` is reported, since
/// jrs never restarts a test JVM part of the way through its share.
#[test]
fn the_gradle_forks_fixture_translates_exactly() {
    let (migration, dir) = migrate_fixture("gradle-forks");
    assert_eq!(migration.manifest.render(None), expected(&dir));

    let migrated = migration.report.migrated.join("\n");
    assert!(
        migrated.contains("test.forks = 4 (from maxParallelForks)"),
        "{migrated}"
    );
    let skipped = &migration.report.not_migrated;
    assert_eq!(skipped.len(), 1, "{skipped:?}");
    assert!(
        skipped[0].starts_with("`forkEvery = 100` — Gradle restarts a test JVM"),
        "{skipped:?}"
    );
}

/// Versions kept in variables, in both DSLs: `ext`, `def`, `val`, `extra` and
/// gradle.properties, used in dependency strings, map notation, platforms, a
/// BOM, a constraint and Spring Boot's plugin. A variable jrs cannot read
/// leaves what uses it out, by name — never in without a version.
#[test]
fn the_gradle_variables_fixtures_translate_exactly() {
    for name in ["gradle-variables", "gradle-variables-kts"] {
        let (migration, dir) = migrate_fixture(name);
        assert_eq!(migration.manifest.render(None), expected(&dir), "{name}");

        let review = migration.report.needs_review.join("\n");
        for line in [
            "nettyVersion = 4.2.4.Final → 2 dependencies — the manifest writes",
            "junitBomVersion = 5.13.4 (from `junitVersion`) → 1 dependency",
            "springBootVersion = 3.5.4 → plugin `org.springframework.boot`",
            "snakeyamlVersion = 2.4 → 1 dependency",
        ] {
            assert!(review.contains(line), "{name}: {review}");
        }

        let skipped = &migration.report.not_migrated;
        assert_eq!(skipped.len(), 2, "{name}: {skipped:?}");
        assert!(
            skipped[0].contains("`buildNumber` is `System.getenv("),
            "{name}: {skipped:?}"
        );
        assert!(
            skipped[1].contains("`h2Version` is assigned more than once"),
            "{name}: {skipped:?}"
        );
        assert!(
            !skipped.iter().any(|s| s.contains("ext")),
            "every variable in `ext {{ }}` was used: {skipped:?}"
        );
    }
}

/// Profiles as a plain `mvn` build picks them: the default one merged in —
/// its property, its dependency and its surefire settings, merged over the
/// project's own — and the ones waiting on `-P`, a property or the JDK
/// listed. surefire's `<forkCount>` becomes `test.forks`.
#[test]
fn the_maven_profiles_fixture_translates_exactly() {
    let (migration, dir) = migrate_fixture("maven-profiles");
    assert_eq!(migration.manifest.render(None), expected(&dir));

    let migrated = migration.report.migrated.join("\n");
    assert!(
        migrated.contains("<profile> postgres — active by default in a plain `mvn` build"),
        "{migrated}"
    );
    assert!(
        migrated.contains("test.forks = 3 (from surefire <forkCount>)"),
        "{migrated}"
    );
    let review = migration.report.needs_review.join("\n");
    assert!(
        review.contains("Maven drops it whenever `release`"),
        "{review}"
    );
    let skipped = migration.report.not_migrated.join("\n");
    for id in ["h2", "release", "jdk25"] {
        assert!(skipped.contains(&format!("<profile> {id} —")), "{skipped}");
    }
    assert!(
        !skipped.contains("maven-gpg-plugin"),
        "a profile left out does not put its plugins in the build: {skipped}"
    );
}

#[test]
fn every_expected_manifest_is_a_manifest_jrs_can_read() {
    for name in [
        "maven",
        "gradle",
        "maven-extras",
        "gradle-kts",
        "maven-kotlin",
        "maven-scala",
        "gradle-kotlin",
        "gradle-groovy",
        "gradle-tasks",
        "gradle-env",
        "gradle-jar",
        "gradle-resources",
        "gradle-suites",
        "spring-boot-gradle",
        "spring-boot-kts",
        "spring-boot-maven",
        "spring-boot-kotlin",
        "ktor-gradle",
        "maven-checkstyle-execution",
        "gradle-checkstyle",
        "maven-openapi",
        "maven-exec",
        "maven-profiles",
        "gradle-forks",
        "gradle-variables",
        "gradle-variables-kts",
    ] {
        let (migration, dir) = migrate_fixture(name);
        let text = migration.render_manifest();
        let parsed = Manifest::parse(&text, &dir.join("jrs.toml"), &dir).unwrap();
        assert!(
            parsed.warnings.is_empty(),
            "{name} produced a manifest with warnings: {:?}",
            parsed.warnings
        );
        assert!(text.starts_with("# Generated by jrs "));
    }
}

#[test]
fn the_maven_report_names_what_it_could_not_translate() {
    let (migration, _) = migrate_fixture("maven");
    let skipped = migration.report.not_migrated.join("\n");

    // Each of these is in the fixture precisely so the report is exercised.
    assert!(skipped.contains("lombok"), "{skipped}");
    assert!(skipped.contains("optional"), "{skipped}");
    assert!(skipped.contains("maven-antrun-plugin"), "{skipped}");
    assert!(skipped.contains("ci"), "the inactive profile: {skipped}");

    let review = migration.report.needs_review.join("\n");
    assert!(review.contains("clamped to 1.2"), "{review}");

    // ...and the understood plugins are not complained about.
    assert!(!skipped.contains("maven-jar-plugin"), "{skipped}");
    assert!(!skipped.contains("maven-compiler-plugin"), "{skipped}");
}

#[test]
fn the_gradle_report_opens_by_admitting_it_is_approximate() {
    let (migration, _) = migrate_fixture("gradle");
    let preamble = migration.report.preamble.as_deref().unwrap();
    assert!(preamble.contains("approximate"), "{preamble}");
    assert!(preamble.contains("review"), "{preamble}");

    let review = migration.report.needs_review.join("\n");
    assert!(review.contains("annotation processors"), "{review}");

    let skipped = migration.report.not_migrated.join("\n");
    assert!(skipped.contains("sharedVersion"), "{skipped}");
    assert!(skipped.contains("does.not.exist"), "{skipped}");
    assert!(skipped.contains("core, web"), "{skipped}");
    assert!(skipped.contains("task `customThing`"), "{skipped}");
    // The checkstyle plugin is a task now, its jars resolved by jrs.
    assert!(!skipped.contains("checkstyle"), "{skipped}");
    let migrated = migration.report.migrated.join("\n");
    assert!(
        migrated.contains("plugin `checkstyle` → Checkstyle task `checkstyle` (post-compile)"),
        "{migrated}"
    );
}

#[test]
fn migration_writes_one_file_and_touches_nothing_else() {
    let scratch = Scratch::new("migrate-write");
    let dir = scratch.join("project");
    copy_dir(&fixtures().join("migrate/maven"), &dir);
    let before = std::fs::read_to_string(dir.join("pom.xml")).unwrap();

    let migration = migrate::plan(&dir, None).unwrap();
    let written = migrate::write(&migration, &dir, false).unwrap().unwrap();

    assert_eq!(written, dir.join("jrs.toml"));
    assert_eq!(
        std::fs::read_to_string(dir.join("pom.xml")).unwrap(),
        before,
        "the original build file must survive untouched"
    );

    // Refuses to clobber, unless told to.
    let error = migrate::write(&migration, &dir, false)
        .unwrap_err()
        .to_string();
    assert!(error.contains("--force"), "{error}");
    migrate::write(&migration, &dir, true).unwrap();
}

/// The round trip SPEC §11.5 asks for: migrate, then build, and check that the
/// resolved classpath matches a checked expectation.
#[test]
fn a_migrated_project_resolves_the_classpath_it_should() {
    let scratch = Scratch::new("migrate-round-trip");
    let fixture = FixtureRepo::new(&scratch);
    let dir = scratch.join("project");
    std::fs::create_dir_all(&dir).unwrap();

    // A pom.xml over the same coordinates the local repository fixture serves,
    // so the round trip stays hermetic.
    std::fs::write(
        dir.join("pom.xml"),
        format!(
            r#"<project>
  <groupId>org.example</groupId>
  <artifactId>migrated</artifactId>
  <version>1.0.0</version>
  <properties><maven.compiler.release>17</maven.compiler.release></properties>
  <dependencies>
    <dependency>
      <groupId>org.example</groupId><artifactId>lib</artifactId><version>1.0.0</version>
    </dependency>
  </dependencies>
  <repositories>
    <repository><id>fixture</id><url>{}</url></repository>
  </repositories>
</project>"#,
            jrs::resolve::repo::file_url(&fixture.root)
        ),
    )
    .unwrap();

    let migration = migrate::plan(&dir, None).unwrap();
    migrate::write(&migration, &dir, false).unwrap();

    let manifest = Manifest::load(dir.join("jrs.toml")).unwrap();
    assert_eq!(manifest.name, "migrated");
    assert_eq!(manifest.java.source, Some(17));

    let fetcher = fixture.fetcher();
    let mut resolution = resolve::resolve(&manifest, &fetcher, 4).unwrap();
    resolve::fetch_jars(&mut resolution, &fetcher, 4).unwrap();

    let names: Vec<String> = resolution
        .classpath(Classpath::Compile)
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        names,
        vec!["lib-1.0.0.jar", "core-1.0.0.jar"],
        "direct dependency first, then its transitive"
    );
}

#[test]
fn detection_reports_what_it_looked_for() {
    let scratch = Scratch::new("migrate-detect");
    let empty = scratch.join("empty");
    std::fs::create_dir_all(&empty).unwrap();

    let error = migrate::plan(&empty, None).unwrap_err();
    assert_eq!(error.exit_code(), 2, "detection failure is a usage error");
    let message = error.to_string();
    assert!(message.contains("pom.xml"), "{message}");
    assert!(message.contains("build.gradle"), "{message}");
}

/// A multi-module build: the root and each member manifest, header aside,
/// against `expected-jrs.toml` beside the build file they come from.
fn assert_workspace_translates_exactly(name: &str) -> migrate::workspace::WorkspaceMigration {
    let dir = fixtures().join("migrate").join(name);
    let migration = migrate::plan_workspace(&dir, None)
        .unwrap()
        .expect("a multi-module build");
    for (file, text) in migration.files() {
        let body: String = text
            .lines()
            .skip_while(|l| l.starts_with('#') || l.is_empty())
            .map(|l| format!("{l}\n"))
            .collect();
        let expected_path = dir.join(&file).with_file_name("expected-jrs.toml");
        let expected = std::fs::read_to_string(&expected_path)
            .unwrap_or_else(|e| panic!("{}: {e}", expected_path.display()));
        assert_eq!(body, expected, "{file}");
        assert!(text.starts_with("# Generated by jrs "), "{file}");
    }
    migration
}

/// A Maven aggregator with a parent: `<modules>` walked through a nested
/// aggregator, the parent's compiler settings and `<dependencyManagement>`
/// in the root, siblings as paths, and what has no counterpart reported.
#[test]
fn a_maven_aggregator_becomes_a_workspace() {
    let migration = assert_workspace_translates_exactly("maven-workspace");
    let dirs: Vec<&str> = migration.members.iter().map(|(d, _)| d.as_str()).collect();
    assert_eq!(dirs, ["core", "libs/util", "web"]);
    let review = migration.report.needs_review.join("\n");
    assert!(
        review.contains("<profile> tooling — lists the modules tools"),
        "{review}"
    );
    let skipped = migration.report.not_migrated.join("\n");
    assert!(
        skipped.contains("bom — a `pom`-packaged module"),
        "{skipped}"
    );
    let web = &migration.members[2].1.report;
    assert!(
        web.needs_review
            .iter()
            .any(|l| l.contains("the `tests` jar of the member `shop-core`")),
        "{:?}",
        web.needs_review
    );
    assert!(
        !migrate::plan(&fixtures().join("migrate/maven"), None)
            .unwrap()
            .manifest
            .name
            .is_empty()
    );
    assert!(
        migrate::plan_workspace(&fixtures().join("migrate/maven"), None)
            .unwrap()
            .is_none(),
        "a single-module build is no workspace"
    );
}

/// A Gradle build with `include`, a version catalog and a `subprojects { }`
/// block.
#[test]
fn a_gradle_multi_project_build_becomes_a_workspace() {
    let migration = assert_workspace_translates_exactly("gradle-workspace");
    assert_eq!(migration.clean(), 1);
    let web = &migration.members[1].1.report;
    assert!(
        web.not_migrated
            .iter()
            .any(|l| l.contains("com.github.ben-manes.versions")),
        "the rest is reported per member: {:?}",
        web.not_migrated
    );
}

/// A suite's `integrationImplementation project(":harness")` is a member in
/// the suite's own table, and the workspace it writes loads with that member
/// upstream of the project, on that suite's classpath alone.
#[test]
fn a_gradle_suite_naming_another_project_depends_on_that_member() {
    let name = "gradle-workspace-suites";
    let migration = assert_workspace_translates_exactly(name);
    let app = &migration.members[0].1;
    assert_eq!(app.manifest.test.suites[0].modules.len(), 1);
    assert!(
        app.manifest.modules.is_empty(),
        "the project's own are none"
    );
    let migrated = app.report.migrated.join("\n");
    assert!(
        migrated.contains("harness = { path = \"../harness\" } (from project(\":harness\"))"),
        "{migrated}"
    );

    let scratch = Scratch::new(&format!("migrated-{name}"));
    let root = scratch.join(name);
    copy_dir(&fixtures().join("migrate").join(name), &root);
    let migration = migrate::plan_workspace(&root, None).unwrap().unwrap();
    migrate::workspace::write(&migration, &root, true).unwrap();
    let (workspace, _) = jrs::workspace::Workspace::find(&root.join("jrs.toml"))
        .unwrap()
        .unwrap();
    let app = workspace.member("app").unwrap();
    let reach = workspace.reach(app);
    assert_eq!(reach.len(), 1, "{reach:?}");
    assert_eq!(workspace.members[reach[0].member].manifest.name, "harness");
    assert_eq!(reach[0].classpath, jrs::resolve::Classpath::Suite);
    assert_eq!(reach[0].suites, ["integration-test"]);
}

/// What a workspace migration writes is a workspace jrs loads.
#[test]
fn a_migrated_workspace_loads() {
    for name in ["maven-workspace", "gradle-workspace"] {
        let scratch = Scratch::new(&format!("migrated-{name}"));
        let root = scratch.join(name);
        copy_dir(&fixtures().join("migrate").join(name), &root);
        let migration = migrate::plan_workspace(&root, None).unwrap().unwrap();
        let written = migrate::workspace::write(&migration, &root, true).unwrap();
        assert_eq!(written.len(), migration.members.len() + 1);
        let (workspace, _) = jrs::workspace::Workspace::find(&root.join("jrs.toml"))
            .unwrap()
            .unwrap();
        let web = workspace.member(if name.starts_with("maven") {
            "shop-web"
        } else {
            "web"
        });
        let web = web.expect("the application is a member");
        let upstream: Vec<&str> = workspace
            .upstream(web)
            .into_iter()
            .map(|(i, _)| workspace.members[i].manifest.name.as_str())
            .collect();
        assert!(upstream.iter().any(|n| n.ends_with("core")), "{upstream:?}");
        // Without --force nothing is overwritten.
        assert!(migrate::workspace::write(&migration, &root, false).is_err());
    }
}

/// `jrs migrate` of a Gradle build resolves the migrated graph once and
/// names where Gradle's highest-wins would take another version than jrs's
/// nearest-wins (SPEC §13.6); a graph that does not resolve is reported, and
/// the migration still succeeds.
#[test]
fn a_gradle_migration_names_where_highest_wins_disagrees() {
    let scratch = Scratch::new("migrate-highest-wins");
    let fixture = FixtureRepo::new(&scratch);
    // newer -> lib:2.0.0, below the project's own lib:1.0.0.
    let newer = resolve::coord::Coord::new("org.example", "newer", "1.0.0");
    fixture.publish_pom(
        &newer,
        "<project><groupId>org.example</groupId><artifactId>newer</artifactId>\
         <version>1.0.0</version><dependencies><dependency><groupId>org.example</groupId>\
         <artifactId>lib</artifactId><version>2.0.0</version></dependency>\
         </dependencies></project>",
    );
    fixture.publish_jar(&newer, b"jar for newer");
    let url = resolve::repo::file_url(&fixture.root);
    let migrate = |name: &str, dependencies: &str, offline: bool| {
        let root = scratch.write(
            &format!("{name}/build.gradle"),
            &format!(
                "plugins {{ id 'java' }}\n\
                 repositories {{\n    maven {{\n        url '{url}'\n    }}\n}}\n\
                 dependencies {{\n{dependencies}}}\n"
            ),
        );
        let root = root.parent().unwrap();
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_jrs"))
            .args(["--progress", "never", "--color", "never"])
            .args(offline.then_some("--offline"))
            .args(["migrate", "--dry-run"])
            .arg("--path")
            .arg(root)
            .env("JRS_CACHE_DIR", &fixture.cache)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(output.status.success(), "{stdout}\n{stderr}");
        (stdout, stderr)
    };

    let (stdout, stderr) = migrate(
        "conflict",
        "  implementation 'org.example:lib:1.0.0'\n  implementation 'org.example:newer:1.0.0'\n",
        false,
    );
    assert!(stderr.contains("Resolving"), "{stderr}");
    assert!(
        stdout.contains(
            "org.example:lib — jrs's nearest-wins picks 1.0.0, Gradle's highest-wins takes 2.0.0"
        ),
        "{stdout}"
    );

    let (stdout, _) = migrate(
        "agreeing",
        "  implementation 'org.example:newer:1.0.0'\n",
        false,
    );
    assert!(!stdout.contains("highest-wins takes"), "{stdout}");

    // Offline, so that looking for it never reaches Maven Central.
    let (stdout, _) = migrate(
        "missing",
        "  implementation 'org.example:absent:1.0.0'\n",
        true,
    );
    assert!(
        stdout.contains("the migrated dependencies did not resolve"),
        "{stdout}"
    );
}
