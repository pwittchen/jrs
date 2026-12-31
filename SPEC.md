# jrs — Design Specification

Working design document for `jrs`, a Java build system written in Rust.
It expands the capability list from [README.md](README.md) into a concrete scope,
so that implementation can start from agreed contracts instead of ad-hoc decisions.

Status: **implemented** — every milestone in the [Roadmap](#12-roadmap) has
landed, workspaces (M10) among them, except the tool dependencies M7 defers and the documentation tools M8
defers. The document still describes the design rather than the code, so where
the two differ the code is authoritative; the deliberate divergences are listed
in [§12.1](#121-where-the-implementation-diverges), and the decisions taken on
[Open questions](#13-open-questions) are recorded there.

---

## 1. Goals and non-goals

### 1.1 Goals

- Build, test, run and package a Java project with **zero configuration
  beyond one `jrs.toml` file** — or, for a project of several modules, one
  `jrs.toml` per module under a workspace root that lists them
  ([WORKSPACES.md](specs/WORKSPACES.md)). Kotlin, Scala and Groovy sources compile
  alongside the Java ones (§7.7), but Java is the default and the JDK is the
  toolchain: jrs stays a Java build system.
- Resolve dependencies (including transitive ones) from Maven Central.
- Be fast: parallel compilation and downloads, incremental where cheap to do so.
- Be a **thin, predictable driver over the JDK toolchain** (`javac`, `java`, `jar`),
  not a reimplementation of it.
- Stay small enough to be readable end to end — this is an experiment, and its
  value is in being understandable.

### 1.2 Non-goals

- Plugin systems or a build DSL (Groovy/Kotlin/XML). Configuration is
  declarative TOML only. User-defined tasks (§7.6) are subprocesses jrs
  launches at fixed lifecycle points; they cannot replace, remove or
  reorder the built-in phases, and no user code runs inside jrs.
- A reactor: one manifest is one module. Several modules build together as
  a workspace ([WORKSPACES.md](specs/WORKSPACES.md)): members declared by a
  root `jrs.toml`, sharing its defaults and one lockfile. A member
  configuring another, build logic at the root, per-module lockfiles and
  composite builds across repositories stay out.
- Publishing artifacts to a remote repository (`deploy`/`publish`). `jrs install`
  writes to a local one (§5.1, `specs/REACH.md` §4): a directory on the
  developer's machine has no credentials, signing or staging.
- JVM languages beyond Java, Kotlin, Scala and Groovy; and for those three,
  anything off the JVM (Multiplatform, JS, Native, Android), compiler
  plugins, kapt/KSP, incremental compilation and compiler daemons (§7.7).
  A compiler daemon is a process that outlives the jrs command that started
  it; a `--watch` session may keep workers per compiler — `javac`, and
  `kotlinc` — for its own lifetime, and a workspace command `javac` workers
  for its own (§7.5), which no later command can reach.
- Installing programs nobody asked for. A JDK is downloaded only for a
  version a project pins, only when the user's config allows it or
  `jrs jdk install` asks, and only from the vendor's API (§7.1). jrs itself
  is fetched only by `jrs self update` and by the `jrsw` scripts a project
  commits (§4.3).
- Android, JPMS module descriptors, annotation-processor configuration,
  built-in code generators, or IDE project file generation. A generator can
  run as a task (§7.6); jrs does not ship one.
- Being a drop-in Maven/Gradle replacement, or *building* from their build files.
  Reading `pom.xml` / `build.gradle` is confined to the one-shot `jrs migrate`
  command (§11); jrs never treats them as a build input at compile time.

### 1.3 Success criterion

A developer can clone a Java project containing only `src/` and `jrs.toml`,
run `jrs run`, and get a working program with dependencies downloaded and
linked — with no JDK-specific flags typed by hand.

---

## 2. Terminology

| Term | Meaning |
| --- | --- |
| **Manifest** | `jrs.toml` at the project root; the single source of build configuration. |
| **Module** | One manifest + its source tree. v1 supports exactly one. |
| **Coordinate** | Maven GAV triple: `group:artifact:version`. |
| **Resolution** | Turning declared coordinates into a flat, deduplicated set of jars. |
| **Classpath** | Ordered list of jars + class directories passed to `javac`/`java`. |
| **Cache** | Local store of downloaded artifacts, shared across projects. |
| **Target dir** | Per-project build output directory (`target/`). |

---

## 3. Project layout

Convention over configuration, Maven-like but simplified:

```
my-project/
├── jrs.toml                  # manifest
├── jrs.lock                  # generated: resolved dependency graph
├── src/
│   ├── main/
│   │   ├── java/             # production sources (*.java)
│   │   ├── kotlin/           # with [kotlin]: *.kt (likewise scala/, groovy/; §7.7)
│   │   └── resources/        # copied verbatim into the jar
│   └── test/
│       ├── java/             # test sources
│       ├── kotlin/
│       └── resources/
└── target/                   # generated, git-ignored
    ├── classes/              # compiled main classes
    ├── test-classes/         # compiled test classes
    ├── deps/                 # symlinks/refs to resolved jars (optional)
    └── my-project-1.0.0.jar  # packaged artifact
```

Rules:

- Package structure mirrors directory structure (standard Java rule); `jrs`
  does not validate it — `javac` already does.
- `src/main/resources/**` is copied into `target/classes/` before packaging,
  preserving relative paths.
- `target/` is fully disposable; deleting it must never lose user data.
- Source roots are overridable in the manifest for projects with a flat `src/`
  layout (see §4.2).

---

## 4. Manifest format (`jrs.toml`)

### 4.1 Full example

```toml
[project]
name = "my-app"
version = "1.0.0"
main-class = "com.example.Main"     # required for `jrs run` and fat jars

[java]
source = 21                          # -> javac --release 21
target = 21                          # optional; defaults to `source`
encoding = "UTF-8"                   # default
javac-args = ["-Xlint:all", "-Werror"]
jdk = 21                             # optional; build with JDK 21 (§7.1)

[run]
jvm-args = ["-Xmx512m"]              # `java` flags for `jrs run`

[test]
jvm-args = ["-Dmode=test"]           # `java` flags for the test JVM

[kotlin]                             # optional: Kotlin alongside Java (§7.7)
version = "2.4.20"                   # the compiler, and the implied kotlin-stdlib

[managed]
# a version for wherever an artifact turns up in the graph (§8.9)
"com.fasterxml.jackson.core:jackson-databind" = "2.17.2"
# a BOM: its <dependencyManagement> versions apply the same way
"org.springframework.boot:spring-boot-dependencies" = { version = "3.3.4", bom = true }

[dependencies]
# short form: version string
"com.google.guava:guava" = "33.0.0-jre"
# no version: [managed] gives it one
"org.springframework.boot:spring-boot-starter-web" = {}
# long form: table
"org.apache.commons:commons-lang3" = { version = "3.14.0" }
"jakarta.servlet:jakarta.servlet-api" = { version = "6.0.0", compile-only = true }
"org.postgresql:postgresql" = { version = "42.7.3", runtime-only = true }
"io.netty:netty-handler" = { version = "4.1.100.Final", exclusions = ["io.netty:netty-codec"] }
# a classifier: in the key, or as `classifier = "..."` in the table
"org.lwjgl:lwjgl:natives-linux" = "3.3.3"
# a jar kept in the project: no coordinate, no transitive graph (§8.8)
ojdbc = { path = "libs/ojdbc11.jar" }

[dev-dependencies]
# available only on the test classpath
"org.junit.jupiter:junit-jupiter" = "5.10.2"

[repositories]
# optional; Maven Central is implicit and always last
# long form: asked only for these groups, and the only one asked for them (§8.7)
internal = { url = "https://nexus.example.com/maven", groups = ["com.acme", "com.acme.*"] }
central = "https://repo1.maven.org/maven2"

[tasks.build-info]
# a user-defined task (§7.6): here a Java file run with the project's JDK
script = "build/GenerateBuildInfo.java"
args = ["{target}/generated/sources", "{project.version}"]
inputs = ["build/GenerateBuildInfo.java"]
outputs = ["{target}/generated/sources"]
source-outputs = ["{target}/generated/sources"]   # compiled with the main sources

[tasks.checksum]
script = "build/Checksum.java"
args = ["{jar}"]

[tasks.format]
# a Java tool from Maven Central, resolved and pinned as the task's own graph
main = "com.google.googlejavaformat.java.Main"
args = ["--replace", "src/main/java/com/example/Main.java"]

[tasks.format.dependencies]
"com.google.googlejavaformat:google-java-format" = "1.22.0"

[hooks]
pre-compile = ["build-info"]
post-package = ["checksum"]
```

### 4.2 Field reference

| Key | Required | Default | Notes |
| --- | --- | --- | --- |
| `project.name` | yes | — | Used for the jar file name. Must be a valid file name. |
| `project.version` | yes | — | Free-form string; used in the jar name. |
| `project.group` | no | — | The Maven group `jrs install` writes the project under; required by that command alone. A workspace member without one takes `workspace.group`, or the root's `project.group`. |
| `project.main-class` | no | — | Fully-qualified class name. Required by `run` and `package --fat`. |
| `project.source-dir` | no | `src/main/java` | Override for flat layouts. |
| `project.test-dir` | no | `src/test/java` | |
| `project.resource-dir` | no | `src/main/resources` | |
| `project.test-resource-dir` | no | beside `test-dir` | `src/test/resources` for the default `test-dir`. |
| `project.target-dir` | no | `target` | |
| `project.jrs-version` | no | — | The oldest jrs that may build the project, as `MAJOR.MINOR` or `MAJOR.MINOR.PATCH` (§4.3). |
| `java.source` | no | detected JDK | Passed as `--release`. |
| `java.target` | no | `java.source` | Only used when it differs from `source`. |
| `java.encoding` | no | `UTF-8` | |
| `java.javac-args` | no | `[]` | Appended verbatim, after jrs-generated flags. |
| `java.javadoc-args` | no | `[]` | Appended verbatim to `jrs doc`'s `javadoc` (§7.4). |
| `java.jdk` | no | — | JDK feature version to build with (§7.1). |
| `run.jvm-args` | no | `[]` | `java` flags for `jrs run`, before `-cp`. |
| `run.java-agents` | no | `[]` | Agents passed as `-javaagent:<jar>` ahead of `run.jvm-args`, from the jars `jrs.lock` pins: `group:artifact` for one on the runtime classpath, `group:artifact:version[:classifier]` for one resolved alone, apart from the graph, and pinned as a `[[tool]]` (§4.4); baked into `--jlink` / `--jpackage` / `--dist` launchers (§9.4, §9.6). |
| `run.env` | no | `{}` | Environment variables for the program, name → string. A task's placeholders (§7.6), except `{jar}` and `{classpath-argfile}`, and `{free-port.<name>}`: a free TCP port, one per name for the whole command; `JRS_*` names are refused. |
| `run.cwd` | no | jrs's own | The program's working directory, relative to the root; placeholders as `run.env`, but no classpath. |
| `test.jvm-args` | no | `[]` | `java` flags for the test JVM. |
| `test.jacoco-version` | no | jrs's default | JaCoCo release for `jrs test --coverage` (§10.2). |
| `test.java-agents` | no | `[]` | As `run.java-agents`, a `group:artifact` looked up on the test classpath (dev-dependencies included), ahead of JaCoCo's agent (§10.2). |
| `test.env` | no | `{}` | As `run.env`, for the test JVM. |
| `test.retries` | no | `0` | Run a failed test again up to this many times (§10.2). One that passes on a retry is reported as flaky, not as passed. `jrs test --retries <n>` overrides it. |
| `test.forks` | no | one per 8 test classes, up to half the cores | Test JVMs a run's classes are split among, run at once (§10.2): Gradle's `maxParallelForks`, surefire's `<forkCount>`. `jrs test --forks <n>` overrides it; `1` keeps one JVM. |
| `test.share-classes` | no | `false` | Map the dependency jars' classes into the test JVM from an archive (§10.2): `true` the AOT cache on JDK 25 and later and a dynamic class-data-sharing archive before, or where the AOT cache cannot be assembled; `"archive"` the dynamic archive on every JDK; `"aot"` the AOT cache on JDK 24 and later (the archive on an older JDK). The class directories then load through the launcher's own class loader, which is why it is opt-in. |
| `test.suites.<name>.*` | no | — | A test suite (§10.2): `test-dir` (required), `test-resource-dir` (beside `test-dir`), `jvm-args`, `env`, `forks`, `retries`, and `[test.suites.<name>.dependencies]`, its own libraries, local jars and workspace members, in the forms of `dependencies.*` but never `compile-only` or `runtime-only`. Compiled against the main and default test classes, the test classpath and its own dependencies into `target/suites/<name>/classes`, and run by `jrs test --suite <name>` only. |
| `test.coverage-minimum` | no | `{}` | Ratios from 0 to 1 that `jrs test --coverage` must reach, per JaCoCo counter: `instruction`, `branch`, `line`, `complexity`, `method`, `class` — e.g. `{ line = 0.80, branch = 0.70 }` (§10.2). Ignored without `--coverage`. |
| `package.add-modules` | no | `[]` | Modules a runtime image needs beyond what `jdeps` finds (§9.4). |
| `package.manifest.*` | no | `{}` | Extra `MANIFEST.MF` main attributes, written after jrs's own in declaration order (§9.1). Values may use `{project.name}` and `{project.version}`; `Main-Class`, `Class-Path`, `Created-By`, `Manifest-Version` and `Name` are jrs's and refused. |
| `package.native-image-args` | no | `[]` | Passed through verbatim to `native-image` by `--native-image` (§9.7). |
| `package.relocate.*` | no | `{}` | Package → the name a fat jar moves it to, or `{ to, exclude }` with `exclude` the classes and `<package>.*` packages under it that stay put (§9.9). `jrs package --fat` applies it. |
| `resources.expand` | no | `[]` | Paths under `project.resource-dir` (`*`, `?`, `**` globs) whose `${name}` placeholders are expanded as they are copied (§7.3). |
| `resources.properties` | no | `{}` | Names `${...}` may use besides `project.name` and `project.version`; values may use `{project.name}` and `{project.version}`. Needs `resources.expand`. |
| `obfuscate.*` | no | — | The table turns obfuscation on (§9.8): `version` (required, exact — the ProGuard release), `keep` (class names whose names must survive), `proguard-args` (passed to ProGuard verbatim). Opt-in; `jrs package --obfuscate` runs it. |
| `kotlin.*`, `scala.*`, `groovy.*` | no | — | The table turns the language on (§7.7): `version` (required, exact), `source-dir` / `test-dir` (`src/main/<lang>` / `src/test/<lang>`), `kotlinc-args` / `scalac-args` / `groovyc-args`, `compiler-jvm-args`, and for Kotlin `plugins` (compiler plugins by name, resolved into the compiler's graph). |
| `dependencies.*` | no | `{}` | Key is `group:artifact` or `group:artifact:classifier` (`{os-classifier}` in a classifier is the host's platform, §8.10); value is a version, or a table with `version` and optionally `classifier`, `exclusions` (`group:artifact` patterns, `*` allowed), and `compile-only` or `runtime-only`. A table without `version`, `{}` at its shortest, takes the version `[managed]` gives it (§8.9). A table with `path` instead is a local jar: the key is a name, the path is relative to the project root, and only `compile-only` / `runtime-only` go with it (§8.8). |
| `dev-dependencies.*` | no | `{}` | Test classpath only; never packaged. Same forms, without `compile-only` or `runtime-only`. |
| `managed.*` | no | `{}` | `group:artifact` → a version the artifact is held to wherever it turns up in the graph, or `{ version, bom = true }`, a BOM whose managed versions apply the same way (§8.9). |
| `repositories.*` | no | Central | Name → base URL, or `{ url, groups }` to confine the repository to those groups (§8.7). `file://~/x` is `x` in the user's home directory, the one piece of shell syntax it takes, so that `file://~/.m2/repository` can be committed. |
| `tasks.<name>.*` | no | `{}` | A user-defined task: one action (`run`, `shell`, `script` or `main`) or none, plus `description`, `args`, `depends-on`, `env`, `cwd`, `inputs`, `outputs`, `source-outputs`, `resource-outputs`, `cache` (keep the outputs in the build cache, default `false`), and `[tasks.<name>.dependencies]` for a `main` or `script` (§7.6). |
| `hooks.*` | no | `{}` | Lifecycle point (`pre-compile`, `post-compile`, `pre-test`, `post-test`, `post-package`, `pre-run`) → list of task names (§7.6). |

### 4.3 Validation

Parsing failures must name the offending key and, where the TOML parser
supplies it, the line/column. Unknown keys are a **warning**, not an error,
so that manifests stay forward-compatible.

Forward compatibility has a limit: a jrs that ignores what it does not
understand can build a newer manifest wrongly. `project.jrs-version`, like
Cargo's `rust-version`, names the oldest jrs that may build the project:
`"0.9"` or `"0.9.1"`, anything else being an error naming the key. It is
checked as soon as `[project]` is found, before any other key is read, so an
older jrs stops with exit `2` — naming the version the project needs, its own
version, and where releases are — instead of warning about keys it does not
know or failing on a form it cannot read. A pre-release suffix on the running
version is ignored (`0.9.0-dev` satisfies `0.9`). `jrs init` and `jrs migrate`
do not write the key. The error names `jrs self update --to <version>`, which
installs that release.

The key is a minimum. Fetching the right jrs, as `gradlew` does, is two other
things. `jrs wrapper [--version <v>]` writes `jrsw` (POSIX `sh`) and
`jrsw.cmd` (Windows) beside the manifest: each holds one jrs version, this
jrs's unless `--version` says, and the SHA-256 of every release archive, read
from that release's `SHA256SUMS` when the scripts are written. Run, a script
looks for `<cache>/dist/<version>/jrs`, and when it is not there downloads the
archive for the machine, checks it against the checksum it carries, unpacks it
there (`tar`, or PowerShell's `Expand-Archive`) and runs it with its
arguments, so every checkout builds with the same bytes. The POSIX script's
platform detection is `website/install.sh`'s, copied in when it is written.
And in CI the `setup-jrs` action's `version: manifest` installs the newest
release `project.jrs-version` allows, as `website/install.sh --version-from
<jrs.toml>` does: `"0.10"` is the newest `0.10.x`, `"0.10.1"` that release
exactly, since a `0.x` minor may break; from `1.0`, the newest release of the
same major version at or above it.

### 4.4 Lockfile (`jrs.lock`)

Generated by resolution, committed by the user. Records every resolved
coordinate with its exact version and a SHA-1/SHA-256 checksum, so builds are
reproducible and offline-capable. Regenerated when `jrs.toml` changes or when
`jrs update` is run. Format: TOML, `[[package]]` array (Cargo-like).

The checksums are pins, not only a record: a jar downloaded while the lockfile
is in use must match its recorded checksum as well as the repository's, or the
download is discarded and the build fails (§8.3). A `-SNAPSHOT` is republished
under one name by design, so it is recorded without a checksum.

A project with Kotlin, Scala or Groovy pins each compiler's graph as well, in
a `[[tool]]` block after the `[[package]]` entries: a `name`
(`kotlin-compiler`), its `roots`, and `[[tool.package]]` entries in the same
format. A compiler decides the bytecode, so an unpinned one would not be
reproducible (§7.7). The file says `version = 2` only when it has `[[tool]]`
blocks, so a Java project's lockfile stays byte-identical, and a jrs that
predates tools refuses a version 2 file rather than drop the pins when it
rewrites it. The implied runtime libraries are ordinary `[[package]]` entries,
and `manifest-checksum` covers them and each language's version. A task with
`[tasks.<name>.dependencies]` pins its graph the same way, in a `[[tool]]`
block named `tasks.<name>` (§7.6), and `manifest-checksum` covers those
dependencies too. So does a java agent named with a version in
`run.java-agents` or `test.java-agents`: it is resolved alone, each of its own
dependencies excluded, since `-javaagent:` loads one jar, and pinned in a
`[[tool]]` block named `run.java-agents.<group>:<artifact>` (or `test.…`),
one per section. An agent named by `group:artifact` comes from the project's
graph and adds nothing, so its lockfile stays byte for byte.

A workspace has one lockfile, at its root, for every member
([WORKSPACES.md §5](specs/WORKSPACES.md#5-one-lockfile)): the resolution of all
the members' dependencies at once. It says `version = 3` and lists the
members' directories in a `members` array after `manifest-checksum`; a member
has no lockfile of its own.

A package whose version `[managed]` decided (§8.9) says `managed = true`. The
line is written only then, and `manifest-checksum` gains `[managed]`'s entries
only when there are some, so a manifest without the table keeps its lockfile
byte for byte.

A `[[package]]`'s `classpath` is `compile`, `provided`, `runtime`, `test` or
`suite` (§8.2). A local jar (§8.8) is a `[[local]]` block after the packages: its
`name`, its `path` as the manifest writes it, relative to the project root, its
`classpath`, and a `sha256` checksum. It needs no new `version`: a jrs that
predates local jars refuses the manifest's `path` key outright, so it never gets
to rewrite such a lockfile. A lockfile without them is byte-identical to one
written before they existed.

A package only a test suite's own dependencies reach (§10.2) says
`classpath = "suite"` and `suites`, the suites that name it, as in
`suites = ["e2e"]`; a local jar a suite names says the same, and a
`suite-roots` table after `test-roots` holds each suite's own entries,
`suite-roots = { e2e = ["g:a"] }`. The lines are written only for a manifest
whose suites declare dependencies, and `manifest-checksum` covers a suite's
table only then, so a lockfile without them is byte-identical to one written
before they existed, and none of this changes `version`. A jrs that predates
them warns about the table as an unknown key and resolves without it.

### 4.5 Editing the manifest

`jrs add` and `jrs remove` change the dependency tables without rewriting the
file: comments, order, quoting and line endings survive. The editor is
line-based. It knows what jrs itself writes — one entry per line, a string or
an inline table — and refuses anything else, with an error saying to edit the
file by hand. That covers sub-table declarations, dotted keys and values
spanning lines. The result must parse back as a manifest before it is written.
If the new graph does not resolve, the original file is restored. The tables
are `[dependencies]` and `[dev-dependencies]`: a test suite's own
(§10.2) is written by hand, and `jrs remove` of a key only a suite names says
so.

---

## 5. CLI surface

```
jrs <command> [options]
```

### 5.1 Commands

| Command | Behaviour |
| --- | --- |
| `jrs build [--watch]` | Resolve → compile main sources → copy resources. `--watch` repeats on every change (§7.5). |
| `jrs test [--debug[=port]]` | `build` + compile test sources + run the test engine (§10.2). `--suite <name>` runs the suite `[test.suites.<name>]` declares instead, `--rerun-failed` runs only what failed last time, `--fail-fast` stops at the first failure, `--retries <n>` overrides `test.retries`, `--forks <n>` overrides `test.forks`, `--shard <i>/<n>` runs the `i`-th of `n` slices of the test classes, `--all` runs every test class rather than those a change reaches, and never takes a passing run from the build cache (§7.8). |
| `jrs run [--debug[=port]] [-- args...]` | `build` + `java [<jdwp>] [<run.java-agents>] <run.jvm-args> -cp <cp> <main-class> args...`, in `run.cwd` with `run.env`. |
| `jrs run --watch` | The same, and on every change to the main sources, resources or the manifest the program is stopped, rebuilt and started again (§7.5). |
| `jrs package` | `build` + produce `target/<name>-<version>.jar`. |
| `jrs package --portable` | Same, with the runtime dependencies in `target/lib/` (§9.3). |
| `jrs package --fat` | Same, but with all runtime dependencies unpacked into the jar. |
| `jrs package --jlink` / `--jpackage [type]` | Also a runtime image or a native package (§9.4). |
| `jrs package --sources` / `--javadoc` | Also `target/<name>-<version>-sources.jar` / `-javadoc.jar` (§9.5). |
| `jrs package --dist` | Also a distribution with launch scripts, zipped into `target/<name>-<version>.zip` (§9.6). |
| `jrs package --native-image` | Also a GraalVM native executable in `target/native` (§9.7). |
| `jrs package --obfuscate` | Obfuscate the packaged jar with ProGuard; needs `[obfuscate]` (§9.8). |
| `jrs package --sbom` | Also a CycloneDX SBOM of the runtime graph, `target/<name>-<version>-cyclonedx.json` (§9.10). |
| `jrs doc` | Generate Javadoc into `target/doc` (§7.4). |
| `jrs install [--repo dir] [--sources] [--javadoc]` | Run `jrs package`, then write a jar without a `Class-Path`, a POM of what was built, and with the flags the sources and Javadoc jars, into `<repo>/<group path>/<artifact>/<version>/`, and list the version in `maven-metadata-local.xml`. The repository is `--repo`, or `<localRepository>` in `~/.m2/settings.xml`, the one piece of Maven's configuration jrs reads, or `~/.m2/repository`. Needs `project.group`; a local jar in `[dependencies]` is refused (exit `2`). At a workspace root, every member, upstream members first (`specs/REACH.md` §4). |
| `jrs clean` | Remove `target/`. |
| `jrs tree [--depth n] [--why artifact] [--tool name] [--task name]` | Print the resolved dependency graph, `n` levels deep, inverted from one artifact to the manifest, a compiler's own graph (§7.7), or a task's (§7.6). |
| `jrs classpath [--test \| --runtime \| --suite <name>]` | Print the resolved classpath to stdout; `--suite` a test suite's (§10.2): its own classes, the test and main classes, then the jars the default tests have and the suite's own. |
| `jrs update` | Re-resolve and rewrite `jrs.lock`; re-check every cached snapshot. |
| `jrs verify` | Re-hash the cached jars against the checksums in `jrs.lock`; exit `1` on a mismatch. |
| `jrs outdated` | List declared dependencies and `[managed]` entries with newer releases, from `maven-metadata.xml`. |
| `jrs licenses [--runtime]` | List each dependency's licences from its POM or the nearest parent's, and warn about each that declares none (§8.11). |
| `jrs audit [--runtime] [--ignore id]` | Check the resolved graph against the OSV vulnerability database; exit `1` on an advisory not ignored (§8.12). |
| `jrs add` / `jrs remove` | Edit `[dependencies]` / `[dev-dependencies]` in place, then re-resolve (§4.5). `jrs add` leaves the version out of what `[managed]` covers (§8.9). |
| `jrs cache path` / `jrs cache prune` | Show or prune the shared cache (§8.6). |
| `jrs jdk list` | Print every JDK jrs can see — the `[jdks]` table's, the one at `JAVA_HOME` or on `PATH`, the installed ones and those `jrs jdk install` downloaded — where each is, and which one the project here would build with (§7.1). |
| `jrs jdk install <n>` | Download the newest GA build of JDK `n` into `<cache>/jdks`, whatever the config says (§7.1), and make its `javac` caches (§7.2). |
| `jrs self check` / `jrs self update [--to <version>]` | Say whether this jrs is the latest release, or replace it with the latest — or with `--to`'s, older ones included — after checking it against the release's `SHA256SUMS`. |
| `jrs wrapper [--version <v>]` | Write `jrsw` and `jrsw.cmd`, which run one pinned jrs release (§4.3). |
| `jrs init [--lib] [--lang java\|kotlin\|scala\|groovy]` | Scaffold `jrs.toml`, a starter class and a starter test: JUnit 5 for Java and Kotlin, MUnit for Scala, and for Groovy Java code with Spock specs (§7.7). `--check` adds a `check` task running PMD's `quickstart` rules as a tool (§7.6), in the `post-compile` hook; it is refused for Kotlin and Scala, whose starters have no Java sources. `--format` adds a `format` task and a `format-check` task in the `post-compile` hook: google-java-format (AOSP style) for Java and Groovy, ktfmt (kotlinlang style) for Kotlin, as the starters are written; refused for Scala. |
| `jrs migrate` | Generate `jrs.toml` from an existing `pom.xml` or Gradle build (§11). |
| `jrs completions <shell>` | Print a bash, zsh or fish completion script. |
| `jrs task <name> [-- args...]` | Run a user-defined task and whatever it depends on (§7.6). A task with `cache = true` is restored from the build cache rather than run, unless arguments follow `--`. |
| `jrs task <name> --watch` | The same, repeated on every change to the task's inputs, the manifest or the source trees (§7.5). |
| `jrs task --list` | List the tasks, their descriptions and the hooks that run them, to stdout. |
| `jrs build --verify-cache` | Compile every unit and run every cached task even when it is up to date, and fail (exit `1`) if the build cache holds other classes or outputs under the same key (§7.8). |
| `--no-build-cache` on `build`, `test`, `run`, `package`, `install`, `task` | Neither restore from nor store into the build cache (§7.8). |
| `--timings` on `build`, `test`, `run`, `package` | Report the wall time of each phase after the summary, with a copy in `target/.jrs/timings.txt` (§5.3.9). |
| `jrs metadata [--no-deps]` | Print the project model as versioned JSON on stdout, for editors and tools; resolves but never compiles (§5.4). |
| `jrs fetch [--sources]` | Resolve and download the dependencies, the compilers, the tasks' tools and the test launcher into the cache without building, and make the `javac` caches (§7.2); `--sources` adds each dependency's `-sources.jar` (§5.4). |

In a workspace, every command acts on every member at the root, and on the
members `-p` names or the member it is run from otherwise, building the
members those depend on first; `classpath`, `add` and `remove` act on one
member, and `update`, `verify`, `fetch`, `outdated`, `licenses` and `audit` on
the workspace's one graph ([WORKSPACES.md §6](specs/WORKSPACES.md#6-commands)).

`--debug[=[host:]port]` on `run` and `test` puts
`-agentlib:jdwp=transport=dt_socket,server=y,suspend=y,address=<port>` ahead of
every other JVM argument, on port 5005 unless given one, and prints a
`Debugging` phase line naming where to attach before the JVM starts waiting. A
bare port is the JDK's localhost-only reading of one; `*:<port>` listens on
every interface. The value is checked while the arguments are parsed, so a bad
port is a usage error (exit `2`). The test JVM runs without the live counter
while it waits.

### 5.2 Global flags

| Flag | Effect |
| --- | --- |
| `-v, --verbose` | Echo every subprocess command line and its exit status. |
| `-q, --quiet` | Errors only. |
| `--offline` | Fail rather than hit the network; use cache + lockfile only. |
| `--jobs <n>` | Cap parallelism — downloads, and in a workspace the members built at once (§5.3.10); defaults to the user config's `jobs` (§8.5), else available cores. `--jobs 1` builds one member at a time. |
| `--manifest-path <p>` | Run against a manifest outside the CWD. |
| `-p, --module <name>` | In a workspace, act on this member and the members it depends on; repeatable. Outside one, a usage error. |
| `--progress <auto\|always\|never>` | Live animated output. `auto` = on when stderr is a TTY. |
| `--color <auto\|always\|never>` | Colour and styling. `auto` = on when stderr is a TTY. |
| `--charset <auto\|unicode\|ascii>` | Glyph set for spinners, bars and trees. |

Exit codes: `0` success, `1` build/test failure, `2` usage or manifest error,
`101` internal error (panic).

### 5.3 Terminal output and progress

A build tool spends most of its time waiting — on the network, on `javac` — and
a static cursor makes a fast tool feel slow. `jrs` therefore ships a real
terminal UI: animated spinners, live progress bars, and ASCII/Unicode art for
the dependency graph and the build summary.

The constraint that keeps this from becoming a liability: **the animation is a
presentation layer over a build that would produce identical results without
it.** It renders to stderr, degrades to plain lines whenever it is not talking
to a human, and never delays the work.

#### 5.3.1 Rules

- **stderr only.** Progress, spinners and banners go to stderr; stdout carries
  only real output (`jrs tree`, `jrs run`'s program output, the task
  `jrs task` names, `--dry-run` manifests), so pipes and redirects stay clean.
- **Degrade automatically.** Animation is off when stderr is not a TTY, under
  `--quiet` or `--verbose` (verbose interleaves subprocess output, which would
  fight the live region), when `NO_COLOR` or `TERM=dumb` is set, or when a CI
  environment variable is detected. In that mode each phase prints one
  plain line when it starts and one when it ends — a log, not a canvas.
- **Never corrupt the terminal.** The cursor is hidden while a live region is
  active and restored by a guard that runs on normal exit, on error, on panic
  and on `SIGINT`/`SIGTERM`. Leaving a user with an invisible cursor is a bug
  of the same severity as a wrong classpath.
- **Never cost time.** Workers publish counters into shared state; a single
  render thread ticks at a fixed ~80 ms (12.5 fps) and draws. No worker thread
  ever writes to the terminal. `--progress never` must not change the build's
  wall-clock beyond noise.
- **Never scroll.** The live region is erased before any permanent line is
  written above it, so scrollback contains a clean transcript with no
  half-drawn frames. Lines are truncated to the terminal width — the live
  region must never wrap, since wrapping breaks in-place redraw.
- **Unicode with an ASCII fallback.** Every glyph has an ASCII twin, selected by
  `--charset` or probed from the locale. No build output is Unicode-only.

#### 5.3.2 Phase lines

Cargo-style, right-aligned in 12 columns, verb in bold green:

```
    Resolving 14 dependencies
  Downloading guava-33.0.0-jre.jar
        Fresh build-info (task)
    Compiling my-app v1.0.0 (47 source files)
    Packaging target/my-app-1.0.0.jar
         Task checksum (post-package)
     Finished package in 2.31s
```

A task prints `Task <name>`, with the hook that ran it in parentheses, or
`Fresh <name> (task)` when its up-to-date check lets it be skipped (§7.6),
or `Restored <name> (task, from the build cache)` when a cached task's
outputs were put back instead of a run (§7.6). A compile unit whose classes came from the build cache prints `Restored
my-app v1.0.0 (from the build cache)` in place of `Compiling` (§7.8).

#### 5.3.3 Spinners

Indeterminate work (POM resolution, `javac`) gets a spinner suffix, frames
advancing on the render tick:

```
unicode: ⠋ ⠙ ⠹ ⠸ ⠼ ⠴ ⠦ ⠧ ⠇ ⠏
ascii:   | / - \
```

#### 5.3.4 Download bars

Parallel downloads render one bar per in-flight transfer, capped at `--jobs`
lines (and at a third of the terminal height), redrawn in place:

```
  Downloading ⠹ 5/14
  [████████████░░░░░░░░]  61%  guava-33.0.0-jre.jar        1.9/3.1 MB
  [██████░░░░░░░░░░░░░░]  30%  commons-lang3-3.14.0.jar    0.2/0.6 MB
  [████████████████████] 100%  checker-qual-3.42.0.jar     verifying…
```

ASCII fallback uses `[####----]`. Completed transfers collapse into a single
summary line (`Downloaded 14 crates in 1.12s`) rather than leaving 14 dead bars
in the scrollback.

#### 5.3.5 Compilation and tests

`javac` reports no progress, so compilation shows a spinner plus the source
count. Tests do have progress: the runner parses the JUnit launcher's output and
maintains a live counter, with a bar of per-test result marks.

```
    Compiling ⠼ 47 source files
      Testing ⠦ 23/31  ✔✔✔✔✔✔✘✔✔✔✔  (22 passed, 1 failed)
```

ASCII fallback: `ok` / `FAIL`, and `+`/`x` marks.

#### 5.3.6 Trees and summaries

`jrs tree` draws box-drawing characters (`├──`, `└──`, `│`) with an ASCII
fallback (`|--`, `` `-- ``), colouring conflict-mediated versions so the
nearest-wins decision from §8.2 is visible at a glance.

The final summary is a small framed block, printed once:

```
  ┌─ jrs ────────────────────────────────┐
  │  build   ok      47 classes          │
  │  deps    14      3 downloaded        │
  │  jar     my-app-1.0.0.jar   412 KB   │
  │  time    2.31s                       │
  └──────────────────────────────────────┘
```

#### 5.3.7 Banner

`jrs init` and `jrs migrate` open with a small ASCII wordmark — once, TTY only,
never in the plain-output mode:

```
   _
  (_)_ __ ___
  | | '__/ __|
  | | |  \__ \
  |_|_|  |___/   a Java build system in Rust
```

No other command prints it. A banner on every `jrs build` would be charming
exactly twice.

#### 5.3.8 Errors

The live region is torn down before any diagnostic is printed, so `javac`
errors, resolution failures and panics always land in a clean terminal — §6.2's
"toolchain output is passed through verbatim" wins over any animation.

#### 5.3.9 Timings

`--timings` on `build`, `test`, `run` and `package` adds a table after the
summary with the wall time of each phase and its share of the total:

```
  phase                           time   share
  resolution (jrs.lock)            4ms    0.1%
  downloads                      1.12s   15.5%
  task build-info (pre-compile)  310ms    4.3%
  compile main: kotlinc          3.02s   41.9%
  compile main: javac            640ms    8.9%
  resources main                   3ms    0.0%
  test JVM                       1.89s   26.2%
  total                          7.21s
```

The rows, in the order the phases ran: `resolution`, or `resolution
(jrs.lock)` when the lockfile answered; `downloads` for the project's jars,
`downloads (<Language> compiler)` for each compiler's and `downloads (test
tools)` for the launcher and JaCoCo; one row per step of a compile unit
(`compile main: kotlinc`, `compile test: javac`), or `compile main (fresh)`
for the staleness check of an up-to-date one; `resources main` and `resources
test`; `task <name> (<hook>)` for each task, with `fresh` when its check let
it be skipped; `test JVM`; `coverage report`; `packaging`; `jdeps`, `jlink`
and `jpackage`. Only leaf phases are rows, so they never overlap, and what the
total has beyond their sum is jrs's own bookkeeping.

The timing is `Session`'s and the table is `ui`'s, so it is the same in the
plain and animated modes (a dim header and a bold total when coloured). `-q`
prints none of it, but the copy is written in every mode, `-q` included:
`target/.jrs/timings.txt`, a comment line naming the command, then
tab-separated `phase` and `ms` columns and a `total` row, for scripts and the
benchmark. `jrs run` reports before the program starts, since the program's
own run is not a build phase. `jrs test` reports for a failing run too; a
command that fails before its summary reports nothing.

#### 5.3.10 Workspace members at once

In a workspace, members whose upstream members have built build at once, up
to `--jobs` of them, each in a session of its own on a thread of its own
([WORKSPACES.md §6.2](specs/WORKSPACES.md#62-building-the-graph)). The transcript reads
the same whatever the timing:

> The earliest unfinished member in build order writes to the terminal; every
> other member writes to a buffer. When the writing member finishes, the next
> member in order is released: its buffer is replayed and it writes straight
> through from then on.

So the plain transcript is line for line the one `--jobs 1` prints, and the
member at the head still streams `javac`'s diagnostics as they arrive. A
member's own spinners and bars stay down while members build at once; the
live region is one spinner naming what runs, `Compiling core, api (2 of 5
modules)`. When a member fails, no other starts, the running ones finish, and
every member that finished is released in build order; the command fails with
the first failure in build order. `--timings` gains a `member <name>` row per
member that built at once.

### 5.4 The project model (`jrs metadata`) and `jrs fetch`

`jrs metadata`, like `cargo metadata`, prints the project as JSON on stdout —
what an editor plugin or a language server needs, without reading `jrs.toml`
itself. It resolves the graph as a build would (from `jrs.lock` when it
matches) but never compiles. `--no-deps` skips resolution: `classpaths` is
`null`, and nothing is downloaded or written. The JSON is written by hand
(`json.rs`; `serde_json` would be a new crate), pretty-printed, with keys in
the order below and every path absolute. `version` is the format version: it
goes up only when a key changes meaning or goes away, and new keys may appear
within a version.

```
{
  "version": 1,
  "jrs": "0.4.0",                          the running jrs
  "project": {
    "name": "my-app",
    "version": "1.0.0",
    "main-class": "com.example.Main",      or null
    "jrs-version": "0.9",                  or null
    "root": "/work/my-app",
    "manifest": "/work/my-app/jrs.toml",
    "lockfile": "/work/my-app/jrs.lock"
  },
  "jdk": {                                 null when no JDK is found
    "home": "/usr/lib/jvm/jdk-21",         or null
    "version": 21,
    "javac": "/usr/lib/jvm/jdk-21/bin/javac",
    "java": "/usr/lib/jvm/jdk-21/bin/java"
  },
  "java": {
    "release": 21,                         what javac --release gets; or null
    "target": null,
    "encoding": "UTF-8",
    "javac-args": []
  },
  "languages": [
    { "name": "java", "version": null, "compiler": null },
    { "name": "kotlin", "version": "2.4.20",
      "compiler": "org.jetbrains.kotlin:kotlin-compiler-embeddable:2.4.20" }
  ],
  "main": {
    "sources": [
      { "language": "java", "dir": "/work/my-app/src/main/java" },
      { "language": "kotlin", "dir": "/work/my-app/src/main/kotlin" }
    ],
    "generated-sources": ["/work/my-app/target/generated/sources"],
    "resources": ["/work/my-app/src/main/resources"],
    "generated-resources": [],
    "output": "/work/my-app/target/classes"
  },
  "test": { the same keys, "output": "/work/my-app/target/test-classes" },
  "suites": [                              only with [test.suites.*], after "test"
    { "name": "integration", the same keys as "test", with
      "output": "/work/my-app/target/suites/integration/classes", and
      "classpath": [ … ] }                 the jars the suite compiles and runs against; null with --no-deps
  ],
  "target-dir": "/work/my-app/target",
  "jar": "/work/my-app/target/my-app-1.0.0.jar",
  "classpaths": {                          null with --no-deps
    "compile": [
      { "coordinate": "com.google.guava:guava:33.0.0-jre",
        "jar": "<cache>/com/google/guava/guava/33.0.0-jre/guava-33.0.0-jre.jar",
        "sources": "<cache>/…/guava-33.0.0-jre-sources.jar" }
    ],
    "runtime": [ … ],
    "test": [ … ]
  },
  "tasks": [
    { "name": "build-info", "description": "Generate BuildInfo", "hooks": ["pre-compile"] }
  ]
}
```

- `generated-sources` and `generated-resources` are the `source-outputs` and
  `resource-outputs` of the tasks the unit's hook reaches (§7.6): known from
  the manifest, whether or not the tasks have run.
- The three classpaths come from the functions the build uses, in the build's
  order (direct dependencies first, §8.2): `compile` is what `javac` gets for
  the main sources, `runtime` what `jrs run` and the jars get, `test` what the
  test JVM gets. They hold jars only; the class directories are
  `main.output` and `test.output`, which jrs puts first. A local jar (§8.8)
  has no coordinate, so its `coordinate` is `null`.
- `sources` is the dependency's `-sources.jar` when it is in the cache, and
  `null` otherwise. A classified artifact (natives, a platform build) points
  at its main artifact's sources.
- `suites` has one entry per test suite (§10.2), in declaration order: the
  keys of `test` for the suite's own directories, and its `classpath`, the
  jars of `test` and the suite's own, in the build's order. A project without
  suites has no `suites` key, so its model is what it was.
- In a workspace, a member's model adds `workspace` (the root's directory) and
  `modules` (the members it depends on, each with its classes directory and
  classpath) after `tasks`, and its `lockfile` is the root's. A member only
  test suites name has `"classpath": "suite"` and `suites`, the names of the
  suites whose classpath it is on. At the root,
  `jrs metadata` prints the workspace's model instead: `version`, `jrs`, a
  `workspace` object and a `members` array of the members' models
  ([WORKSPACES.md §7](specs/WORKSPACES.md#7-tooling)). A single project's model
  is unchanged.

`jrs fetch` resolves and downloads everything a build and a test run need —
the dependencies, the compilers (§7.7), each task's own tools (§7.6) and the
JUnit launcher when there is a JUnit to derive it from — without building, so
a CI job can warm the cache and
run `--offline` after it. On the project's JDK, when it is installed, it also
makes the compiler caches a build would otherwise make (§7.2): `javac`'s AOT
cache or archive and its worker's, when there are none. `--sources` also downloads the `-sources.jar`
(classifier `sources`) of every dependency, under the usual `Downloading` line
and bars, which is what an editor needs for go-to-definition. They are cached
in the Maven layout beside the jars, checked against the repository's
checksum like any download, and not pinned in `jrs.lock`. A sources jar no
repository has is a warning, not an error: many artifacts publish none, and
nothing a build does needs one.

---

## 6. Architecture

Single binary, library-first: all logic lives in `src/lib.rs` modules so it can
be unit-tested without spawning the CLI. `main.rs` is five lines: a call into
`cli::main()`, which parses the arguments, and an exit with its code.

```
src/
├── main.rs           # five-line entry point: exit(cli::main())
├── lib.rs            # public API surface for tests
├── cli.rs            # command definitions and dispatch
├── completions.rs    # bash/zsh/fish scripts, from the clap definition
├── config.rs         # the per-user config file (§8.5)
├── manifest.rs       # jrs.toml parsing + validation + defaults
├── edit.rs           # format-preserving edits to the dependency tables (§4.5)
├── lockfile.rs       # jrs.lock read/write
├── project.rs        # layout discovery, source globbing, target dir mgmt
├── toolchain.rs      # locate the JDK (pin, JAVA_HOME, PATH), version probe
├── compile/
│   ├── mod.rs        # compile units and their steps, fingerprint, staleness, argfiles
│   ├── javac.rs      # javac and javadoc invocation
│   ├── incremental.rs # file-by-file compilation of a Java unit (§7.2)
│   ├── share.rs      # class-data-sharing archives for the compiler JVMs (§7.2)
│   ├── impact.rs     # which test classes a change reaches (§10.2)
│   └── lang.rs       # Kotlin, Scala, Groovy: compilers, runtime libraries, flags (§7.7)
├── image.rs          # jdeps, jlink, jpackage (§9.4)
├── resolve/
│   ├── mod.rs        # resolution algorithm, conflict mediation
│   ├── coord.rs      # GAV parsing, comparison, version ordering
│   ├── pom.rs        # POM XML parsing: deps, parent, properties, dependencyMgmt
│   ├── metadata.rs   # maven-metadata.xml: versions, snapshot builds
│   ├── repo.rs       # HTTP fetch, URL layout, checksum verification
│   └── cache.rs      # local artifact store, pruning
├── migrate/
│   ├── mod.rs        # build-system detection, manifest emission, report
│   ├── maven.rs      # pom.xml → Manifest (reuses resolve::pom)
│   └── gradle.rs     # build.gradle[.kts] → Manifest
├── package.rs        # jar creation, MANIFEST.MF, fat-jar merging
├── runner.rs         # `java` invocation for run + test
├── test.rs           # test discovery and engine launch
├── task.rs           # user tasks: plan, cycles, placeholders, env, fingerprints (§7.6)
├── ui/
│   ├── mod.rs        # output mode detection (TTY, NO_COLOR, CI), phase lines
│   ├── render.rs     # render thread, live region, cursor guard
│   ├── progress.rs   # shared counters, spinners, download bars
│   └── glyphs.rs     # unicode/ascii glyph sets, tree drawing, banner
└── error.rs          # error types, user-facing formatting
```

### 6.1 Data flow

```
jrs.toml ──parse──► Manifest
                       │
                       ├──► Project (layout, source file list)
                       │
                       └──► Resolver ──► wave 1: compile classpath + compilers
                                  │                  │
                                  │                  ▼
                                  │   Project + Classpath ──► Compiler ──► target/classes/
                                  │                                (or the build cache, §7.8)
                                  └──► wave 2: the other jars, behind the compile
                                                     │
                                    join ◄───────────┘ ──► jrs.lock ──► full Classpath
                                                                            │
                                              ├──► Packager ──► *.jar  ◄────┤
                                              ├──► Runner   ──► java   ◄────┤
                                              └──► Tester   ──► junit  ◄────┘
```

The two waves of downloads are §8.4's: on a cold cache the main compile
waits only for its own classpath, and everything after it waits for the
join.

### 6.2 Key design decisions

- **Shell out to the JDK.** `javac`, `java` and `jar` are located once and
  invoked as subprocesses. No JNI, no bundled compiler.
- **Argfiles over long command lines.** Source lists and classpaths are written
  to `target/.jrs/javac-main.args` (and `javac-test.args`) and passed as
  `@argfile`, sidestepping OS command-line length limits.
- **Errors are values.** A single `JrsError` enum with `thiserror`; the CLI
  layer decides how to render it. No `unwrap()` outside tests.
- **Toolchain output is passed through verbatim.** `javac` diagnostics are
  already good; jrs does not reformat them.
- **The UI is a layer, not sprinkled `println!`s.** Build code reports progress
  by updating shared state; only `ui/` touches the terminal. That is what keeps
  the animated and the plain modes (§5.3) the same build, and what makes the
  library testable without a TTY.

---

## 7. Build pipeline

### 7.1 Toolchain discovery

1. `JAVA_HOME/bin/javac` if `JAVA_HOME` is set.
2. Otherwise `javac` from `PATH`.
3. Probe `javac -version`; fail with an actionable message if absent or older
   than the manifest's `java.source`.

Result is cached for the process lifetime.

A project may pin a JDK feature version. It is a version, not a path, since a
path belongs to one machine and the manifest is committed. The pin comes from
`java.jdk`, else `.java-version` (jenv, asdf, mise), else `.sdkmanrc`. A pinned
version is looked for in this order:
1. The user config's `[jdks]` table (§8.5).
2. The JDK above, if it is that version.
3. The JDKs installed in the usual places:
   - SDKMAN!, asdf, mise, IntelliJ and Gradle toolchain directories
   - `/Library/Java/JavaVirtualMachines`, `/usr/lib/jvm` and `Program Files`
   - the `JAVA_HOME_<n>_<arch>` variables CI setups export

   - `<cache>/jdks`, where `jrs jdk install` puts them

Installed JDKs are identified by their `release` file, so looking costs reads
and not JVM starts. The newest build of the pinned version wins. None found →
the download step below when the user's config turns it on, and otherwise an
error naming the versions that were, and saying that `jrs jdk install <n>`
downloads it. Only a pin triggers a download: an unpinned project without a
JDK fails as above, since `java.source` is a minimum, not a choice. With
`--offline` nothing is downloaded, and the error says so.

**Downloading a pinned JDK.** With `jdk.download = true` in the user config
(§8.5), or `JRS_JDK_DOWNLOAD=1`, a pinned version found nowhere is
downloaded, as `jrs jdk install <n>` downloads one on request:

1. The vendor's API — Adoptium's, `jdk.url`, for Temurin, the only vendor —
   names the newest GA build of the version for this OS and architecture
   (`/v3/assets/latest/<n>/hotspot`), with its archive's URL and SHA-256.
2. The archive streams to a temp file in `<cache>/jdks/`, hashed as it
   arrives, behind a byte-counting download bar.
3. Its SHA-256 is compared before anything is unpacked; a mismatch deletes
   it and fails.
4. It is unpacked into a temp directory there: `tar -xzf` on macOS and Linux,
   the `zip` crate on Windows, refusing an entry that would land outside it.
5. The JDK's home is the directory holding `release` within three levels
   (`Contents/Home` in a macOS bundle), checked with `javac -version`.
6. The archive's top directory is renamed to
   `<cache>/jdks/temurin-<version>-<os>-<arch>/`, so an interrupted install
   leaves nothing a lookup could pick, as for cache jars (§8.3).

The phase lines are `Downloading JDK 21.0.5+11 (temurin, linux-x64)` and
`Installed JDK 21.0.5+11 in <path>`. The JDK goes in no lockfile — an archive
differs per platform and `jrs.lock` does not — and jrs changes neither
`PATH` nor `JAVA_HOME`. No other vendor, no early-access build and no GraalVM
(§9.7) is downloaded. The checksum comes from the same API as the archive, so
it catches a broken download, not a compromised host, as `jrs self update`'s
does for GitHub.

Other JDK tools (`javadoc`, `jdeps`, `jlink`, `jpackage`) are taken from beside
the selected `javac`, and a JDK that lacks one is an error naming it.
`native-image` is looked for there too (§9.7): a JDK without it is not GraalVM,
and the error says how to build with one that is — `JAVA_HOME`, or `java.jdk`
with its home in the `[jdks]` table. jrs does not look for a GraalVM JDK on its
own.

### 7.2 Compilation

- Glob `**/*.java` under the source root — and with another language on, every
  root for every language's extension (§7.7).
- Compute a staleness check: the unit is stale if a source changed, or if the
  settings did — the flags, the source list, and the classpath, including a
  jar's size or modification time, which is how a snapshot rebuilt under the
  same path is noticed. A source has changed when its contents have: one
  whose size or mtime moved is hashed and compared with the index below, so a
  touched file is not a change. A unit without an index compares the newest
  source with the newest `.class` in `target/classes/`.
- A Java-only unit compiles **file by file** when it can. Every build records
  in `target/.jrs/<unit>.index` which classes each source compiled to, tied
  by their `SourceFile` attribute, with each class's API digest (as below),
  its constants, and the unit's classes it refers to. With the settings
  unchanged, the next build deletes the changed sources' classes and runs
  `javac` over those sources alone, with `target/classes` first on `-cp`. If
  the API of a class they compile to changed, the change is followed in
  rounds. A class that only gained members — the same header (flags,
  supertypes, signature, annotations, nesting), and every member it had —
  compiles, in the next run, the sources that refer to it or to one of its
  subtypes, which inherit what it gained. When all it gained is methods with
  a body, only the sources that hold a subtype of it or a new name in a
  constant pool: overload resolution looks only at methods of the name
  called, so any other source compiles to the same bytes. A field, an abstract
  method, which breaks a lambda that never names it, or a nested class is not
  told apart this way. Those whose own API is then
  unchanged end the walk, and those whose API changed start the next round.
  Any other API change — a member removed or changed, a new header, a nested
  class gone — and a walk past four rounds compile every source that refers
  to a changed class, and every source that refers to one of theirs,
  transitively, since a subclass passes an inherited change on to its own
  users. A change that stays inside method bodies compiles one source. The
  classes are the ones a whole build would write, byte for byte.
- The tests, and a workspace member, follow the class directories they
  compile against the same way: `target/classes` for the tests, the
  upstream members' for a member. Their index also records each class there
  the sources refer to, with its supertypes there, as it was when they were
  compiled against it. When that API changes, the unit compiles the sources
  that refer to a changed class, narrowed by name as above — and what reaches
  those, for a change more than an addition — and goes on in rounds, instead
  of compiling whole; a
  top-level class appearing in or going from those directories, a changed
  constant there, or a processor or Groovy AST transformation among their
  classes compiles it whole, as before.
- The whole unit is compiled instead, into an emptied `target/classes/`, when
  file by file cannot be sure. That means changed settings or no index; a
  source added or deleted, or a top-level class that appeared or went away,
  since a simple name elsewhere may now mean a different class; a changed
  compile-time constant, which `javac` inlines without a reference back; a
  class not tied to exactly one source; annotation processors or `javac`
  plugins (a `-processor*` or `-Xplugin` flag, or a processor registered on
  the classpath or in `target/classes` without `-proc:none`); a
  `module-info.java`; and any unit with Kotlin, Scala or Groovy. Emptying
  the directory first means a class whose source was deleted or renamed
  cannot survive onto the classpath or into the jar.
- A failed `javac` run leaves the index saying that every source it was given
  must be compiled again, and the next build deletes every class no
  unchanged source owns before it compiles.
- The test unit compiles against `target/classes`, and counts it by its API,
  not its bytes (compile avoidance): its fingerprint holds a digest of what
  `javac` can see of those classes from another unit. That is each class's
  flags, supertypes and nesting, and every non-private member's name,
  descriptor, generic signature, annotations, exceptions and constant value,
  since `javac` inlines constants. Method bodies, private members, and local
  and anonymous classes are left out. A main change that alters that API
  recompiles the tests; one that does not leaves them fresh. Kotlin and Scala
  classes count by their bytes, since inline functions and macros carry
  bodies across the boundary, and so does every class once the main classes
  register an annotation processor or a Groovy AST transformation, which run
  while the tests compile.
- Invoke:
  ```
  javac --release <n> -encoding <enc> -d target/classes \
        -cp <resolved classpath> <javac-args> @sources.args
  ```
- Non-zero exit → surface `javac` stderr and exit `1`.
- A `javac` run over at most 100 sources of a file-by-file compile starts its
  JVM with `-J-XX:TieredStopAtLevel=1 -J-XX:+UseSerialGC`: a JVM that lives a
  second never gets to use C2 or G1, and pays for starting them. A
  whole-unit compile keeps the JVM's defaults. Either maps the one `javac`
  archive below, which only a whole-unit compile writes.
- Every compiler JVM — `javac`, kotlinc, scalac, groovyc — maps the classes
  it loads from a class-data-sharing archive of its own, in the shared cache
  under `cds/`, keyed by the JDK (its home and module image) and the
  compiler's classpath. The first run dumps one into a temporary file
  (`-XX:ArchiveClassesAtExit`), which jrs renames into place only when that
  run succeeded, as the cache writes a jar; later runs read it
  (`-XX:SharedArchiveFile`). CDS logging is off (`-Xlog:cds*=off`), so an
  archive the JVM cannot map is skipped in silence. A dumping run that fails
  runs once more without the flags, since a JVM that cannot write its dump
  does not start. No archive is used on a JDK without its default CDS
  archive, or when `compiler-jvm-args` hold CDS flags of their own. The
  archive changes nothing a compiler writes, so it is not in the
  fingerprint. From JDK 25 `javac` maps a JEP 483 AOT cache instead,
  `cds/javac-jdk<n>-<key>.aot`, keyed by the JDK: its classes kept linked,
  and the method profiles of the run that recorded it (JEP 515). It is made
  as the test JVM's is below: a run records (`-XX:AOTMode=record`, quietly),
  and jrs assembles the cache from that record once the run succeeded. A
  `javac` that maps it, or records it, is started as
  `java -cp <cache>/cds/javac-classpath com.sun.tools.javac.Main`, an empty
  directory for its class path, rather than as the `javac` launcher, so
  that the `javac` worker can map the same cache with its program after
  that class path ([BEATING_THE_DAEMON_4.md](specs/BEATING_THE_DAEMON_4.md)
  §6). With `JDK_JAVAC_OPTIONS` or `JDK_JAVA_OPTIONS` set, which only one of
  the two launchers reads, `javac` keeps its launcher and maps no cache.
- `javac`'s archive is never made inside an edit. Only a whole-unit compile
  writes it; a file-by-file run maps it with its quick flags, which still
  save a one-file compile about a tenth over the full JIT with the same
  cache, and never records. Nor does any build wait for it
  ([BEATING_THE_DAEMON_3.md](specs/BEATING_THE_DAEMON_3.md) §2): the
  first command that finds no archive trains one on a thread of its own,
  started before the resolution when the tree is clean, by compiling a small
  workload embedded in jrs (the cache holds no project's data), and joins
  that thread before it exits. It leaves `<archive>.seen`, holding its
  process id; a command that finds the marker and still no archive records
  one in a whole-unit compile of its own instead. `jrs fetch` and
  `jrs jdk install` train it too. An AOT cache is assembled on a thread the
  command joins at its end, beside whatever the command still does, and
  each archive has one recorder per command.
- The `javac` worker (§7.5) maps an archive of its own, from JDK 25 an AOT
  cache keyed by the JDK and the worker's program, recorded by the first
  worker of the first command that finds none and by no other in its pool.
  Outside `--watch` it records its first compile alone and is then
  stopped, its exit, dump and assembly beside the rest of the command,
  while a new worker takes its place; under `--watch` it records over its
  whole life. A workspace command starts its workers while the
  workspace's graph is read, on the first member's JDK when it is
  installed: as many as the most members that can compile at once, up to
  `--jobs`. The first is primed with a one-class compile of its own, the
  others with the training workload, which they compile while the first
  member does; a compile takes the idle worker that has answered the most,
  then the longest running, and of the members ready at once, the one
  with the most members still to build after it starts first. One that
  compiled nothing is killed at the end. `jrs build` and `jrs run` stop the
  workers at once as soon as the last member has compiled. A single-module
  build, which starts no worker to record it, trains it on a thread of its
  own beside `javac`'s, on the same embedded workload, the first time a
  command finds it missing, and joins that thread before it exits; from
  JDK 25 it only builds the worker's program there, and a worker without a
  cache of its own maps `javac`'s, since a second training held up the
  first command by a quarter of a second
  ([BEATING_THE_DAEMON_4.md](specs/BEATING_THE_DAEMON_4.md) §6).
  `jrs fetch` and `jrs jdk install` train it too. A run over a few files
  is forked rather than sent to a one-command worker that would start
  without its archive, when the forked `javac` maps its own. A single-module compile that follows an API change
  into a second round sends the later rounds to a worker of its own, when
  that worker's archive is there, and starts it beside the first round when
  other sources name a class that round compiles; that worker never records
  one, since its exit is on the build's path: without one, it maps
  `javac`'s. The test JVM gets one only with `test.share-classes`, which
  moves the class directories off its `-cp` (§10.2): CDS refuses to dump a
  classpath with a non-empty class directory, and `target/classes` is one.
  A temporary dump a minute old that was never put in place — a `--watch`
  session's worker ended with ctrl-c — is deleted when the next one starts.
- A stale unit is first looked up in the build cache (§7.8): an entry for
  its inputs as they are now is extracted into an emptied output directory,
  the fingerprint and the index are written as a compile would write them,
  and the phase line says `Restored` instead of `Compiling`. After every
  successful compile, whole or file by file, the unit's output — less what
  the resource sync put there — is stored under the same key.
- A unit with Kotlin, Scala or Groovy sources runs that language's compiler
  first, into the same output directory and under the same fingerprint; such
  a unit is all-or-nothing (§7.7).

### 7.3 Resource handling

Copy `src/main/resources/**` into `target/classes/`, preserving structure,
skipping files whose mtime and size match the destination. Test resources go to
`target/test-classes/` the same way.

A resource deleted from the source tree is deleted from the output too. Since
the output directory is shared with `javac`, jrs records the resources it
copied (`target/.jrs/resources-main.list`, `resources-test.list`) and only ever
removes paths from that record — never a class file or a processor's output.

**Expansion.** The main resources `resources.expand` names are expanded as
they are copied, not copied byte for byte (`expand.rs`): `${name}` becomes the
property's value, `\${` a literal `${`, and any other `$` is text. The
properties are `project.name`, `project.version` and `resources.properties`.
An unknown name, an unclosed `${` or a file that is not UTF-8 fails the build
with the file and line. An expanded file is compared by content rather than
mtime, since its output also depends on `jrs.toml`: a new version must reach
it though the file is unchanged. This is the declarative half of Gradle's
`processResources { expand(...) }` and Maven's `<filtering>`; the Groovy
template half (`$name`, `<% %>`) is build code and stays out.

### 7.4 Documentation

`jrs doc` documents the main sources, generated ones included, into
`target/doc`, which is emptied first so a deleted class does not keep its
page. The tool follows the unit's language (§7.7):

| Unit holds | Tool | Reads |
| --- | --- | --- |
| Java, or Java + Kotlin | `javadoc` | the Java sources; Kotlin's are left out with a warning, and the build runs first so that `javadoc` finds their classes |
| Scala 2.13 (+ Java) | Scaladoc, `scala.tools.nsc.ScalaDoc` in the compiler's graph | every source, Java included |
| Scala 3 (+ Java) | `org.scala-lang:scaladoc_3` at `scala.version` | the TASTy in `target/classes`, so the build runs first; Java sources have none and are left out with a warning |
| Groovy (+ Java) | `org.apache.groovy:groovy-groovydoc` at `groovy.version` | every source, Java included, relative to its root |

`javadoc` is driven the way `javac` is: the main sources and the compile
classpath go into `target/.jrs/javadoc.args`, the flags are `--release`, the
encodings and a title, and `java.javadoc-args` is appended verbatim.

Scaladoc and Groovydoc run on the project's JDK as `java
@target/.jrs/<scaladoc|groovydoc>.args`, as the compilers do, with
`compiler-jvm-args` for their JVM; `javadoc-args` is not passed to them. Their
graphs are resolved when `jrs doc` needs them and are not pinned in
`jrs.lock`, like the test launcher's. From Scala 3.9 on, scaladoc's graph gets
`com.fasterxml.jackson.core:jackson-annotations:2.21` as a second root, since
nearest-wins would otherwise give it a version too old to start with
(`JVM_LANGUAGES.md` §9). Groovydoc gets `-javaVersion=JAVA_<n>` for the
release, and no classpath, since it only parses.

Every tool's output is passed through verbatim. Groovydoc skips a source it
cannot parse and still exits 0, so jrs fails the run on its message. A tool
that does not know the release fails with its own message, and jrs adds the
one-line hint it adds for compilers (§7.7).

### 7.5 Watch mode

`jrs build --watch` and `jrs test --watch` run the command, then poll the
manifest, the source trees (every language's roots, §7.7) and the resource
trees every 300 ms. Each poll is a size and
mtime picture over the same sorted walk a build does. They run the command
again once a change has settled. A failure is reported and waited out rather
than ending the loop, since the next save is usually the fix. The manifest is
re-read on every run.

The `inputs` of every task (§7.6) are watched too, and `jrs task <name>
--watch` runs the same loop. Nothing under `project.target-dir` is ever
watched, so a task's output cannot retrigger it.

**Restarting the program.** `jrs run --watch` starts the program as a child
with the terminal handed to it, as `jrs run` does, and watches while it runs:
the manifest, the main source and resource trees and the tasks' inputs, but
not the tests, which the program never sees. On a change it stops the program
— `SIGTERM` on Unix, so shutdown hooks run and a port is released, and a kill
after ten seconds; a kill on Windows — with a `Stopping` line, then builds
and starts it again. A program that exits by itself gets its `Finished` line
and is not restarted until something changes; a failed build is waited out the
same way. It is what Spring's devtools and a Ktor `-t` build give, with no
agent in the program: a new JVM per change.

**A warm `javac`.** A watch session keeps one `javac` worker JVM for its
own lifetime, started the first time a `javac` step runs and sent every
later one, the first build's included. The worker is a hundred lines of
Java (`compile/JavacWorker.java`) embedded in jrs and compiled on first use
with the project's own `javac` into
`<cache>/worker/<jrs version>-jdk<n>/worker.jar`, so jrs ships no binary and
downloads nothing; a jar rather than a class directory, so that it gets a
class-data-sharing archive of its own (§7.2). Each request is one line on
its stdin, an id and the argfile jrs writes for a forked `javac` anyway; the
worker runs `ToolProvider.getSystemJavaCompiler().run(…, "@" + argfile)`,
which builds a new context and file manager for every call, and answers on
stdout with `jrs-worker <id> <exit code> <stdout bytes> <stderr bytes>` and
both streams, which pass through verbatim as a forked run's do. While a
request runs, `System.out` and `System.err` are that request's, so an
annotation processor printing cannot break the protocol. Under `-v` jrs
says `started a javac worker (pid <n>)` and names each request.

The worker is a child of the jrs process and nothing else can reach it: it
exits when its stdin closes, which happens however jrs exits, `SIGKILL`
included. jrs starts a new one after 50 compilations, to bound what a
processor's leaked class loaders cost, and whenever the JDK changes. A
worker that dies, answers garbage or takes far longer than a forked `javac`
would (two minutes, or ten times its slowest answer) is killed, and that
step runs as a forked `javac`, whose output alone reaches the terminal.
Each kind of worker is a pool: a request takes an idle JVM or starts one,
and gives it back once answered, so members compiling at once get a JVM
each. Outside `--watch`, a workspace command that builds more than one
member holds a pool of `javac` workers for its own lifetime, so the JIT the
first member warmed serves the members after it; a single-module build
forks `javac`, since it would pay the worker's start-up for one compile, and
no command but a `--watch` session gets a `kotlinc` worker. This is not a
compiler daemon (§1.2): a daemon outlives the command that started it and is
found again by later ones.

**A warm `kotlinc`.** The same session keeps a second worker for a Kotlin
unit's first step, under the same rules. Its program,
`compile/KotlincWorker.java`, is compiled the same way into
`<cache>/worker/kotlinc-<jrs version>-jdk<n>/` and runs with the Kotlin
compiler's jars on its classpath and `kotlin.compiler-jvm-args` on its JVM; it
reaches `K2JVMCompiler` by reflection, through the
`exec(PrintStream, String...)` every Kotlin CLI tool has, so one program
serves every Kotlin version. A forked `kotlinc` reads its own arguments and
sources from an argfile of their own, `target/.jrs/kotlinc-<unit>.compiler.args`,
passed to it as `@argfile` from the launcher's; the worker is sent the same
file, so a forked and a warm run read the same bytes. It starts a new JVM
after 20 compilations, since the compiler keeps more static state than
`javac`, and whenever the JDK, the compiler's classpath or its JVM flags
change. On `examples/orders`, `kotlinc` takes 1.1 s forked and 0.3 s warm
(`cargo bench --bench kotlinc`). The incremental Kotlin compiler and the
Build Tools API stay out: this is the same whole-unit compile, warm.

### 7.6 Tasks and hooks

A task is a named command in `[tasks.<name>]`, run as a subprocess. `[hooks]`
attaches tasks to fixed points in the built-in commands. The built-in phases
cannot be removed, replaced or reordered, and no user code runs inside jrs.

**Actions.** A task has exactly one of:

- `run` — an argument vector, with no shell. The program is looked up on
  `PATH`, the JDK's `bin/` first, or taken relative to the root if it contains
  a path separator. The portable choice.
- `shell` — one string, for `sh -c` on Unix and `cmd /C` on Windows. Not
  portable; `jrs task --list` marks it `(sh)`.
- `script` — a `.java` file, run by the project's JDK in source-launcher mode
  (`java <file> <args…>`). Portable, since it needs only the JDK jrs found.
- `main` — a class from the task's own dependencies, run by the project's JDK
  as `java @target/.jrs/tasks/<name>.tool.args <class> <args…>`, the argfile
  holding `-cp` and their classpath.

A task with no action only runs its `depends-on`; one with neither is a
manifest error. `args` follow the action: appended to `run`, passed to the
`script` or the `main` class, and a `shell` string's positional parameters
(`$1`…). `depends-on` names
tasks or the built-ins `build`, `test`, `package` and `doc`. `env` adds
variables, `cwd` is relative to the root. Task names match `[a-z][a-z0-9-]*`
and may not be a built-in command's name.

**Tool dependencies.** `[tasks.<name>.dependencies]` takes the
`[dependencies]` value forms (§4.2), without `compile-only`, `runtime-only`,
local jars or a version left to `[managed]`. It is the classpath of a `main`
action, and of a `script`, which gets the same argfile ahead of its file; on
any other task it is a manifest error, as is a `main` without it. The
dependencies are resolved as a graph of their own that never meets the
project's, as a compiler's is (§7.7), and pinned in `jrs.lock` as a `[[tool]]`
block named `tasks.<name>` (§4.4). They are downloaded with everything else
when the graph is resolved afresh, so that the lockfile pins their checksums,
and otherwise when the task first runs. `jrs tree --task <name>` prints the
graph, and `jrs cache prune` and `jrs verify` see it as they see the
compilers'. Checkers are tools like any other, so there is no lint plugin:
`jrs init --check` scaffolds a `check` task whose `main` is PMD's CLI over the
main Java sources, run by `post-compile`.

**Hooks.** Each value is a list of task names; a hook cannot hold a command
inline, so anything it runs can be run alone with `jrs task`.

| Hook | Runs |
| --- | --- |
| `pre-compile` | After dependencies are resolved, before the main sources are globbed and compiled. |
| `post-compile` | After main classes and resources are in `target/classes`. |
| `pre-test` | After the main build, before test sources compile. |
| `post-test` | After the test launcher, only if the tests passed. |
| `post-package` | After the jar, and any image, is written. |
| `pre-run` | After the build, before the program starts. |

Commands include each other, so their hooks do too: `build` fires the two
compile hooks, `test`, `package` and `run` add their own, and `doc` fires
`pre-compile`, since it documents generated sources too. A hook runs every time
its point is reached, whether or not `javac` had work to do; skipping work is
the task's own business. `tree`, `classpath`, `update`, `verify`, `outdated`,
`licenses`, `audit`, `add`, `remove`, `cache`, `init`, `migrate`, `completions`, `self` and `clean` never
run a task. That is a guarantee: inspecting a freshly cloned project is safe.

**Ordering.** Tasks run serially, and each runs at most once per invocation.
So does each built-in: `build` in the `depends-on` of a task hooked into
`jrs test` does not build a second time. `depends-on` entries run in the order
the list names them, depth-first, dependencies before dependents, and a hook's
tasks run in the order the hook lists them. A built-in in `depends-on` runs as
its command would, hooks included, but without that command's `Finished` line
and summary box. `test` runs with no filters, and `package` builds the plain
thin jar.

**Validation**, at parse time (§4.3). Unknown keys in a task or in `[hooks]`
warn. These are errors:

- a `depends-on` or hook entry naming an unknown task;
- a cycle, named in full (`a → b → a`), including one through a built-in, such
  as a `pre-compile` task that depends on `build`;
- `source-outputs` or `resource-outputs` outside `project.target-dir`;
- an `env` name starting with `JRS_`;
- an unknown placeholder, or a classpath placeholder in a path-valued key
  (`cwd`, `inputs`, `outputs`, `source-outputs`, `resource-outputs`);
- `{jar}` in a task reachable from any hook but `post-package`, unless the task
  depends on `package`;
- `cache = true` on a task without both `inputs` and `outputs`, on one that
  uses `{jar}`, on one the `post-package` or `pre-run` hook reaches, or with
  an output outside the root, or that is the root or `project.target-dir`
  itself (see **Cached tasks** below).

Tasks do not feed `manifest-checksum`, so adding one does not re-resolve;
their `dependencies` do, since those are resolved.

**Placeholders.** `run`, `args`, `cwd`, `env` values, `inputs`, `outputs` and
the `*-outputs` lists are expanded before the process starts. `{{` and `}}` are
literal braces.

| Placeholder | Value |
| --- | --- |
| `{root}`, `{target}` | Project root and `project.target-dir`, absolute. |
| `{project.name}`, `{project.version}` | From `[project]`. |
| `{classes}`, `{test-classes}` | `target/classes`, `target/test-classes`, absolute. |
| `{classpath}`, `{runtime-classpath}`, `{test-classpath}` | Exactly what `jrs classpath`, `jrs classpath --runtime` and `jrs classpath --test` print. `{classpath}` is `target/classes`, then the compile jars. |
| `{classpath-argfile}` | `target/.jrs/tasks/<name>.cp.args`, holding `-cp <compile classpath>`, for `java @{classpath-argfile}`. A long classpath in an argument vector overflows the OS limit. |
| `{sources-argfile}` | `target/.jrs/tasks/<name>.sources.args`, written as the task starts: the project's own main and test sources, of every language, one absolute path per line, generated ones left out. For a formatter or checker that reads its file list as `@file`. Not in a path-valued key. |
| `{jar}` | The packaged jar. |

A classpath placeholder resolves dependencies if nothing else has, lockfile
first; a standalone `jrs task` then resolves but does not compile. `{jar}` in a
task run before `package` has run in the same invocation is a build error
telling the user to add `package` to `depends-on`. `shell` strings get no
placeholders, since the shell already expands `$VAR`; one that mentions
`JRS_CLASSPATH` or `JRS_RUNTIME_CLASSPATH` resolves dependencies the same way.

**Environment.** A task inherits jrs's environment, plus `JAVA_HOME` (the JDK
of §7.1, pin honoured), `PATH` with `$JAVA_HOME/bin` first, `JRS_TASK`,
`JRS_HOOK` (when a hook ran it), `JRS_ROOT`, `JRS_TARGET_DIR`,
`JRS_CLASSES_DIR`, `JRS_PROJECT_NAME`, `JRS_PROJECT_VERSION`,
`JRS_CLASSPATH` and `JRS_RUNTIME_CLASSPATH` (once resolved), `JRS_JAR` (once
packaged), `JRS_OFFLINE=1` under `--offline`, and `SOURCE_DATE_EPOCH=315532800`,
the timestamp jrs's own jars carry. The task's `env` wins over all of these
except the `JRS_` names it may not set.

**Up-to-date checks.** Only a task with both `inputs` and `outputs` can be
skipped. Entries are files or directories relative to the root, a directory
meaning everything under it, walked as sources are; there are no globs. The
fingerprint covers the expanded action (argv or shell string, `args`, `cwd`,
`env`), the JDK version, each input's path, size and mtime, the value of
every classpath placeholder the task uses, with each jar's size and mtime, and
the size and mtime of each jar of the task's own dependencies. It
is written to `target/.jrs/tasks/<name>.fingerprint` after a successful run and
deleted on failure. A task is fresh when the fingerprint matches and every
output exists: it prints `Fresh <name> (task)` and does not run. `jrs clean`
forgets every fingerprint.

**Cached tasks.** `cache = true` keeps a task's outputs in the build cache
(§7.8), so that a clean checkout, a CI machine or a branch switch restores
them instead of running the task. It is opt-in, never inferred: a task is
arbitrary code, and only its author can say it reads nothing it did not
declare. `jrs migrate` never writes it. The design record is
[TASK_OUTPUT_CACHE.md](specs/TASK_OUTPUT_CACHE.md).

- *When.* The fingerprint stays first: the cache is asked only when the task
  is not fresh. A hit prints `Restored <name> (task, from the build cache)`
  and replays none of the output the task printed when it ran; a miss runs
  it, and a successful run is stored. `jrs task <name>` restores as a hook
  does; with arguments after `--` it neither restores nor stores.
- *The key*, of kind `task`, holds no absolute path and no mtime: the task's
  name; its launch after expansion, with a `run` program by the name written
  in the manifest (not as found on `PATH`, which the key cannot vouch for),
  `cwd` and its own `env`, all with `{root}` and `{cache}` in place of the
  checkout's paths; a `script` file by its contents; each input file by its
  path and SHA-256, a missing one as missing; each jar of the task's own
  `dependencies` by its identity (§7.8); for each classpath the task reads,
  each jar by its identity and each class directory by the hash of every
  file in it — by bytes, not by API, since a task may run the classes it
  reads; and each output by its path.
- *Where outputs may be.* Under the root, always. Under
  `project.target-dir` they are restored freely. Elsewhere, an output is
  restored only when it does not exist or holds exactly the files the task's
  last run or restore left there: `target/.jrs/tasks/<name>.outputs` records
  each by path and hash. Any other file in it is the user's, and the task
  runs instead, with a `-v` line naming the file. After `jrs clean` there is
  no record, so the first build runs such a task.
- *Restoring* removes each output, file or directory, then writes the
  entry's files, then the record and the fingerprint. *Storing* follows a
  successful run; a failed one stores nothing and forgets the record. A task
  whose outputs hold a symbolic link is never stored, which `-v` says.

**Generated sources and resources.** The `source-outputs` and
`resource-outputs` of tasks reached from `pre-compile` feed the main compile
unit (every `.java` under them joins the source list) and `target/classes`
(synced with the record-keeping of §7.3). Those of tasks reached from
`pre-test` feed the test unit and `target/test-classes`; a task both hooks
reach runs once, in `pre-compile`, and feeds the main unit. On a task no
`pre-compile` or `pre-test` hook reaches they are ignored, with a manifest
warning. They must lie under `project.target-dir`: `jrs clean` must never lose
user data, watch mode must not retrigger on a generator's output, and the
compile fingerprint already covers generated files through the source list.
The "no `.java` files" check runs after `pre-compile`, so a project whose
sources are all generated still builds.

**Running.** `cli.rs` emits the phase line for every task (§5.3.2).

- The task named on `jrs task <name>` inherits the terminal, as `jrs run`'s
  program does, and receives the arguments after `--` (as positional
  parameters, for `shell`). `jrs task` exits with its exit code.
- Tasks run by hooks or as dependencies have stdin closed, and both output
  streams passed through verbatim to stderr, so stdout stays the command's own.
  One that exits non-zero stops the command with a build error naming it:
  exit `1`, after its output.
- A program that cannot be started is a build error naming it and the `PATH`
  that was searched.
- `--verbose` echoes the expanded command, the working directory and the
  `JRS_` variables.
- `jrs task --list` writes to stdout. Completions cover `jrs task` and its
  flags, but not task names: nothing calls back into jrs at completion time.

### 7.7 Other JVM languages

Kotlin, Scala and Groovy compile alongside Java, on the JVM only. The design,
the alternatives, and what the spike before it found are in
[JVM_LANGUAGES.md](specs/JVM_LANGUAGES.md); this is the contract.

**Turning one on.** A `[kotlin]`, `[scala]` or `[groovy]` table turns the
language on and pins its compiler. `version` is required and exact: at least
Kotlin 2.0, Scala 2.13.9 or 3.3, or Groovy 4.0. `source-dir` and `test-dir`
add a root (`src/main/<lang>` and `src/test/<lang>` by default);
`kotlinc-args` / `scalac-args` / `groovyc-args` are appended verbatim, and
`compiler-jvm-args` go to the compiler's JVM.

**Sources.** Every root of a unit — `project.source-dir` and each language's —
is scanned for every extension (`.java`, `.kt`, `.scala`, `.groovy`), so a
`.kt` file under `src/main/java` compiles too. A source in a language that is
off is a manifest error naming the table to add, rather than a file silently
left out. So is a unit with two languages besides Java, since neither
compiler reads the other's sources. Main and test are separate units: Kotlin
main code with Groovy tests is fine.

**The runtime library** — `kotlin-stdlib`; `scala-library` on 2.13,
`scala3-library_3` on 3.0–3.7 and both from 3.8; `org.apache.groovy:groovy` —
is an implied dependency at the compiler's version, resolved as if declared
last in `[dependencies]`, so it wins nearest-wins against transitive copies. A
declaration in either table replaces it: Groovy in `[dev-dependencies]` keeps
it off the runtime classpath. A declaration at another version warns. It is
never written into `jrs.toml`, and `jrs tree` labels it `(implied by [kotlin])`.

**The compiler** is a tool: resolved from the project's repositories as a
graph of its own, never mediated against the project's, pinned in `jrs.lock`
(§4.4), and run on the project's JDK (§7.1). It is
`kotlin-compiler-embeddable`, `scala3-compiler_3` or `scala-compiler`, or
Groovy's core jar, and it is downloaded like the test launcher, under a
`Downloading <artifact> (<Language> compiler)` line.

**A unit's steps** share one output directory, one fingerprint and one
staleness decision (§7.2):

| Unit holds | Step 1 | Step 2 |
| --- | --- | --- |
| Java only | `javac` | — |
| Kotlin or Scala (+ Java) | the compiler, over its own sources and the Java ones, which it reads for their symbols | `javac` over the Java sources, step 1's classes first on `-cp` |
| Groovy (+ Java) | `groovyc -j`, which runs `javac` itself (joint compilation) | — |

The fingerprint covers every step's flags, the compiler's version and jars,
and the sources, and any change reruns every step into an emptied directory.
The phase line counts by language:
`Compiling orders v1.0.0 (2 Kotlin + 1 Java source files)`.

**Invocation.** `java @target/.jrs/<kotlinc|scalac|groovyc>-<unit>.args`. The
one argfile holds the compiler's JVM flags, its classpath, its main class, its
flags and the sources, in the `java` launcher's quoting, which is `javac`'s.
The compilers' own `@file` readers disagree about backslashes and about what a
file may hold, so jrs does not use them. Output is passed through verbatim.

**Flags.** `java.source`, or the JDK's version, is the one release for every
language:

| Language | jrs generates |
| --- | --- |
| Kotlin | `-no-stdlib -no-reflect -jvm-target <n> -Xjdk-release=<n> -module-name <name>`; the tests get `-module-name <name>_test -Xfriend-paths=target/classes`, so they see `internal` declarations |
| Scala | `-encoding <enc>`, and `-java-output-version <n>` on 3 or `-release <n>` on 2.13; `-color:never` on 3 when jrs's output is not coloured |
| Groovy | `--encoding=<enc>` and `-Dgroovy.target.bytecode=<n>` for its JVM; with Java sources, `-j -J=-release=<n>` and `java.javac-args` translated: `-F=<flag>` for a single token, `-J=name=value` or `-F=-name=value` for a known `-name value` pair. An argument the rule cannot place is a manifest error. |

A compiler that does not know the release fails with its own message, and jrs
adds one line: lower `java.source`, or raise the language's version.

**Around the build.** `jrs run` suggests `<main-class>Kt` when that is the
only class of the two. `jrs doc` runs Scaladoc or Groovydoc, and `javadoc` over
a Kotlin unit's Java sources (§7.4). `jrs
outdated` lists each `<lang>.version` against its compiler's releases, `jrs
tree --tool <name>` prints a compiler's graph, `jrs add` warns about a `_2.13`
or `_3` suffix that does not match `[scala]`, and `jrs verify` and `jrs cache
prune` cover the pinned compilers (§8.6). Resolution warns about a Scala 2
library newer than its compiler, two Scala lines' builds of one library, and a
pre-1.8 `kotlin-stdlib-jdk7`/`-jdk8` beside a Kotlin 2 stdlib.

### 7.8 Build cache

The fingerprints in `target/.jrs/` say whether `target/` is up to date; they
cannot bring back what a branch switch, a `git stash` or a `jrs clean` threw
away. The build cache can (`build_cache.rs`). It holds three kinds of entry,
all content-addressed: a compile unit's output, a passing test run's
reports, and the outputs of a task that says `cache = true` (§7.6). The
design record is `specs/FASTER_BUILDS.md` §5, and for tasks
`specs/TASK_OUTPUT_CACHE.md`. Each kind's key text starts with its kind, so
no task key can equal a compile or a test key.

**Keys.** An entry's key is a SHA-256 over a text that holds no absolute path
and no modification time, so that two checkouts of one commit, in two
directories or on two machines, share their entries. A compile unit's text
holds:

- jrs's version, which generates the flags, and the JDK: its `release` file,
  which names the vendor, the version and the build, or `javac -version`'s
  output on a JDK without one;
- the unit's generated and user `javac` flags without `-cp`, with the project
  root written `{root}` and the shared cache's `{cache}`;
- each classpath entry: a resolved jar by its coordinate and the checksum
  `jrs.lock` pins, a local or unresolved jar by its content hash, a class
  directory by the main classes' API digest (§7.2), which the test unit
  already counts;
- the other language's compiler: its language, version, JVM and compiler
  flags, and its own graph's jars as above;
- each source by its path, placeholders applied, and the SHA-256 of its
  contents (taken from the unit's index while a source's size and mtime
  match it).

A unit that cannot be keyed — a jar that cannot be read, a class directory no
API digest stands for — is compiled, as it would have been without a cache.
An annotation processor on the classpath is covered by its jar, and its
options by the flags. A processor or AST transformation that reads a file it
was not given, or an environment variable, is outside the key: such a build
runs with `--no-build-cache`. That is the trust Gradle's cache asks of a
task's declared inputs.

**Compile entries.** A stale unit is looked up before it is compiled (§7.2).
A hit empties the output directory, writes the entry's files into it, then
the fingerprint, then the incremental index by the same pass a whole compile
ends with — the index holds paths and mtimes, so it is rebuilt, never stored.
Resources are not in an entry: the resource sync copies them after a restore
as after a compile. Every successful compile, whole or file by file, stores
every file in the output directory that the resource sync did not put there
(`resources-<unit>*.list` say which), so a processor's generated resources
are kept. Restored classes are byte-identical to compiled ones because both
are what the compiler wrote.

**Test entries.** A `jrs test` run of the whole suite — no `--filter`, tags,
`--method` or `--rerun-failed` — that ran every test class and passed with
no flaky test is stored, its reports and its counts, under a key over the
test record's settings (§10.2: the JVM's arguments and environment, the
launcher, the scan directory) with jars by identity and paths relative, and
every file in the class directories by its hash. A later run whose class
directories hash the same, after a branch switch or on another machine,
puts the reports back and prints

```
     Testing 214 test classes: passed in the cached run (`--all` runs them)
```

instead of starting the JVM; the `post-test` hook still runs. `--all`,
`--coverage` and `--debug` neither read nor write test entries. A run that
finds no test class reaching a change (§10.2) says so before the cache is
asked.

**Task entries.** A task's entry holds each output's files under its index
(`0/…`, or `0` alone for an output that is a file) and `jrs-task.txt`, which
says whether each output was a directory, a file or absent, and each file's
mode, `644` or `755`, so that a generated launcher keeps its execute bit.
Its key is §7.6's.

**Storage.** An entry is a zip written as jars are: entries sorted, the fixed
1980 timestamp, fixed permissions — `644`, or `755` for a task's executable
file. It lives at
`<cache>/build/<k[0..2]>/<key>.zip`, written to a temporary file and renamed.
A hit records its use in the entry's access time, as a cached jar does
(§8.3). An entry that does not read back as a zip, or names a path outside
its directory, is a miss and is deleted, so the next store writes it again.

**Remote.** A remote cache is the same keys over HTTP, or a directory behind
a `file://` URL: `GET <url>/<key>.zip` on a local miss, kept locally on a
hit, and `PUT <url>/<key>.zip` after a store **only** when pushing is turned
on. It is configured per machine (§8.5), reached through the `[proxy]`
settings with the credentials it names, with a 5-second connect and a
2-minute overall timeout. A remote that fails or answers anything but 200, 404
or 410 is reported once under `-v` and left alone for the rest of the command.
Task entries are read from it, and pushed to it, only under `[build-cache]
tasks = true`: a task's output can be code that runs outside any JVM — a
script, a bundle served to browsers — and its key trusts the declared
inputs and a `run` program's name.

**Trust.** Anyone who can push can put classes into every build that reads
the cache. So pushing is off unless asked for, push rights belong to CI
alone, and an entry is only ever read by its content key: a client cannot be
served an entry for other inputs, only a wrong value under the right key.
`jrs build --verify-cache` compiles every unit and runs every cached task
the build reaches, up to date or not, and fails (exit `1`) naming the first
file that differs from what the cache holds under the unit's or the task's
key; with nothing held, it stores what it compiled or the task wrote.

**Turning it off.** `--no-build-cache` on `build`, `test`, `run`,
`package` and `task`, `JRS_BUILD_CACHE=off`, or `[build-cache] enabled =
false` (§8.5). Removing `cache = true` turns it off for one task.
The local cache is on by default, as the dependency cache is; a remote one
exists only when configured. None of it can fail a build: a cache that
cannot be read or written costs the speed-up, and nothing else.

---

## 8. Dependency resolution

### 8.1 Repository layout

For `group:artifact:version`, the artifact URL is:

```
<repo>/<group with . → />/<artifact>/<version>/<artifact>-<version>.jar
<repo>/<group with . → />/<artifact>/<version>/<artifact>-<version>.pom
```

Both are fetched; the POM drives transitive resolution.

A classified artifact is `<artifact>-<version>-<classifier>.jar` in the same
directory, described by the unclassified POM. A `-SNAPSHOT` published to a
remote repository is stored under a timestamped name
(`lib-1.0-20240101.120000-3.jar`). The `maven-metadata.xml` in the version
directory names the current build. Without one, as in a local `~/.m2`, the
plain `-SNAPSHOT` name is used. The `maven-metadata.xml` one level up lists
every published version, which `jrs outdated` and `jrs add` read.

### 8.2 Algorithm

1. Seed a work queue with the manifest's direct dependencies.
2. For each coordinate: fetch the POM (cache first), parse it.
3. Interpolate `${...}` properties; walk `<parent>` chains and apply
   `<dependencyManagement>` to fill in missing versions. Then a version the
   manifest's `[managed]` holds an artifact to (§8.9) replaces whatever the
   POM asked for, wherever in the graph the artifact turns up.
4. Collect `<dependencies>` with scope in {`compile`, `runtime`} — skip
   `provided`, `system`, `test`, and any `<optional>true</optional>` entry.
   Honour `<exclusions>`, and the manifest's own. A `<type>` of `jar`,
   `bundle`, `ejb` or `maven-plugin` is a jar; `test-jar` is the jar
   classified `tests`; `pom` contributes dependencies but no jar; anything
   else is skipped with a warning. A classifier is part of an artifact's
   identity.
5. Enqueue unseen coordinates; repeat until the queue drains.
6. **Conflict mediation: nearest-wins** (Maven semantics) — the version at the
   shallowest depth from the root wins; ties broken by declaration order.
   Emit a warning naming both versions when they differ. A managed version is
   settled before mediation (step 3), so every path to a managed artifact
   asks for the same version and there is nothing to mediate; as in Maven, a
   version the manifest declares still wins for its own dependency, at depth 1.
   Every package also lands on one of five classpaths:
   - compile: needed at runtime too
   - provided: a `compile-only` dependency, and whatever only it brings in
   - runtime: a `runtime-only` dependency, and whatever only it brings in —
     run, packaged and tested with, never compiled against by the main sources
   - test
   - suite: reached only from a test suite's own dependencies (§10.2), and so
     on the classpath of the suites that name it, and of no other

   A package reached several ways lands everywhere one of them puts it:
   `provided` and `runtime` together make `compile`, and `test` adds nothing
   to either, since tests see every classpath; `suite`, which only a suite
   sees, adds nothing to any of them. The test sources compile and run
   against one classpath, so a `runtime-only` jar is on both, as Maven's
   `runtime` scope is. A package widened after its own dependencies were walked
   hands the wider classpath down to them.
7. Write `jrs.lock`; build the classpath in stable, deterministic order
   (direct dependencies first, then transitives, each sorted by coordinate).

Cycles in the graph are possible in the wild; the `seen` set makes them
terminate. Version ranges (`[1.0,2.0)`) are **rejected with a clear error** in
v1 rather than silently mishandled.

**Test suites.** What the suites' own `[test.suites.<name>.dependencies]`
name (§10.2) is walked last, in layers: the main sources' and the default
tests' graph is settled first, as it is for a manifest without suites, and
then the suites' roots seed a walk of the same kind, suite by suite in
declaration order, over the same selected set. So a suite never changes what
the layer before it settled: a package already selected keeps its version and
its classpath, and a suite that asks for another version of one gets the
selected one, with a warning that names the suite and both versions, even if
its request is nearer than the one that was taken. Between suites,
nearest-wins holds, ties to the suite declared first, and a package two
suites reach is on both. A package the default tests reach as well lands on
`test` or wider, which every suite has, and names no suite. A `[managed]`
version still replaces whatever a POM or a suite asks for.

### 8.3 Caching

- Location: `$XDG_CACHE_HOME/jrs` (Linux), `~/Library/Caches/jrs` (macOS),
  `%LOCALAPPDATA%\jrs\cache` (Windows). Override via `JRS_CACHE_DIR`.
- Layout mirrors the Maven repository path, so the cache is inspectable.
- Every download is checksum-verified against the `.sha1` sibling file;
  mismatch → delete and fail loudly. When the jar is pinned in `jrs.lock`, the
  download must match the pin too. A jar already in the cache is not re-hashed
  on every build; `jrs verify` does that on demand.
- Downloads are written to a temp file and atomically renamed, so an
  interrupted run cannot leave a corrupt jar.
- `--offline` uses the cache exclusively and errors on a miss.
- When a cached snapshot is due, it is checked again against its repository.
  It is due once a day (Maven's default policy), on every build when it came
  from a `file://` repository, and whenever `jrs update` runs. If that
  repository cannot be reached, the cached copy is used, with a warning.
  Identical bytes are not rewritten, so a check that finds nothing new does
  not force a recompile.
- A cached file's last use is recorded in its access time, at most once a
  day, for `jrs cache prune --unused-for` (§8.6). Its modification time, which
  the compile fingerprint reads, is left alone.
- On a cold cache a build downloads in **two waves**. The first is the main
  compile's classpath (`compile` and `provided` jars) and the compilers'
  graphs, in the foreground under the `Downloading` line and its bars; the
  second, every other jar of the graph (runtime-only and test jars), starts
  on a thread of its own once the first is in, and downloads while the main
  sources compile. Starting it only then, rather than as soon as the first
  wave is handed to the worker pool (`specs/FASTER_BUILDS.md` §4.2), is a
  deliberate simplification: the second wave can never take bandwidth or a
  worker from the jars the compiler waits for. The build joins it at the end
  of `build()`, before anything that may need its jars — the post-compile
  hook's tasks, compiling the tests, packaging, running — or earlier, when a
  pre-compile task asks for a classpath.
- `Downloading <n> artifacts` is printed once, before `Compiling`, with `n`
  counting both waves, so `--progress never` prints today's transcript. If
  the second wave is still running at the join, the download bars take over
  with what it has left. An error it met is held and reported at the join,
  with the message and exit code it would have had before; a main compile
  that fails first is reported first. Warnings it collects are said at the
  join.
- A freshly resolved `jrs.lock` is written only once every jar's checksum is
  known, at the join: a fresh resolution whose main compile fails leaves no
  lockfile, and the next build resolves again. With everything cached there
  is no second wave and no thread. `jrs fetch`, `jrs metadata`, `jrs tree` and
  the other commands that do not compile download in one wave. The test
  launcher is not part of the second wave: `jrs test` fetches it after the
  build as before, so its `Downloading` line keeps its place.

### 8.4 Parallelism

- POM fetches and jar downloads run concurrently, bounded by `--jobs`
  (default: core count, min 4 for network-bound work).
- Resolution is breadth-first by level so each level's fetches batch together.
- Both download waves (§8.3) use `--jobs` workers; the second runs only once
  the first is done.
- Resource copying parallelises trivially; `javac` is invoked once and
  parallelises internally.

### 8.5 Network access and user configuration

`jrs.toml` is committed, so nothing that belongs to a person or a machine may
live in it. Those settings go in a per-user file: `$XDG_CONFIG_HOME/jrs/config.toml`
(`~/.config/jrs/config.toml`) on Unix and macOS, `%APPDATA%\jrs\config.toml` on
Windows, or wherever `JRS_CONFIG` points. It is parsed like the manifest —
unknown keys warn, errors name the key — and a missing file means every default.

| Key | Effect |
| --- | --- |
| `jobs` | Default for `--jobs`. |
| `proxy.url`, `proxy.no-proxy` | An explicit HTTP proxy. Without it, `HTTPS_PROXY` / `HTTP_PROXY` / `ALL_PROXY` / `NO_PROXY` apply. |
| `mirrors.<repo>` | Fetch repository `<repo>` (Central included) from another URL; `*` covers every repository without a mirror of its own. `file://` repositories are never mirrored. |
| `credentials.<repo>` | `username` + `password`, or `token`; each secret may instead be read from a variable named by `password-env` / `token-env`. |
| `jdks.<n>` | The home of JDK `n`, for a pinned version jrs would not find on its own (§7.1). |
| `build-cache.enabled` | `false` turns the build cache off (§7.8); it is on by default. |
| `build-cache.url` | A remote build cache, `http(s)://` or `file://`, read on a local miss. |
| `build-cache.push` | Whether this machine writes to the remote: `true` on CI, and nowhere else. Default `false`. |
| `build-cache.credentials` | The `[credentials.<name>]` entry the remote is reached with; `JRS_REPO_<NAME>_*` apply to it as to a repository. |
| `audit.url` | An OSV-compatible API for `jrs audit` (§8.12), instead of `https://api.osv.dev`; `JRS_AUDIT_URL` overrides it. |
| `jdk.download` | `true` downloads a pinned JDK that is installed nowhere jrs looks (§7.1). Default `false`; `JRS_JDK_DOWNLOAD=1` (or `true`) turns it on, `0` off, over the file. |
| `jdk.vendor` | The vendor to download from; `"temurin"`, the only one, and the default. |
| `jdk.url` | The vendor's API, or a mirror of it. Default `https://api.adoptium.net`. |
| `build-cache.tasks` | Whether the remote also serves, and with `push` takes, the entries of tasks that say `cache = true` (§7.6, §7.8). Default `false`: the remote holds compile and test entries only. |

- Credentials from `JRS_REPO_<NAME>_USERNAME` + `JRS_REPO_<NAME>_PASSWORD` or
  `JRS_REPO_<NAME>_TOKEN` override the file. They are sent only to the
  repository they are named for, and never appear in `{:?}` output.
- A mirror changes where bytes come from, not what the project is: the
  manifest checksum in `jrs.lock` is computed from `jrs.toml`'s own URLs.
- A repository's `groups` (§8.7) decide whether it is asked at all; a mirror
  then changes where the bytes of the ones that are asked come from, and
  credentials still go by the repository's name.
- A failed connection, a dropped body, or an HTTP 429/500/502/503/504 is
  retried up to three attempts in total with a doubling backoff. A 404 or 410
  moves on to the next repository; a 401 or 403 fails at once and says where
  credentials go.
- CI configures the build cache through its environment:
  `JRS_BUILD_CACHE=off` turns it off, `JRS_BUILD_CACHE_URL` sets the remote
  and `JRS_BUILD_CACHE_PUSH=true` (or `1`) turns pushing on, each overriding
  the file.

### 8.6 Cache maintenance

The cache is shared and only grows, so it can be pruned. `jrs cache path`
prints where it is. Pruning removes whole version directories, so an
artifact's jar, POM, checksums and snapshot records go together, and parents
left empty go too:

- `jrs cache prune` keeps what some project's `jrs.lock` names, the compilers
  in its `[[tool]]` blocks included, and removes the rest. Every build records its lockfile's path in `<cache>/.jrs/projects`.
  This is machine-local bookkeeping, which is why it may hold absolute paths
  when `jrs.lock` never does. Lockfiles that no longer exist are forgotten. An
  empty record, or a lockfile that cannot be read, stops the prune rather than
  risking a guess.
- `jrs cache prune --unused-for <days>` removes what no build has used for that
  long (§8.3), whatever references it.

Either takes `--dry-run`. The JDKs `jrs jdk install` put in `<cache>/jdks`
(§7.1) are left alone unless `--jdks` is given, since one is slow to fetch
again; each then goes whole, as a version directory does. What a lockfile does not name — parent POMs, BOMs,
the test launcher, JaCoCo — is pruned too, and downloaded again when next
wanted. So are the class-data-sharing archives under `cds/`, which the next
run dumps again, and the `javac` worker's program under `worker/`.

The build cache's entries under `build/` (§7.8) go one by one rather than by
directory, each by its own last use: `--unused-for` keeps the entries builds
still hit, and a plain prune drops all of `build/`, since no lockfile names
an entry.

### 8.7 Repository groups

A repository in the long form,
`internal = { url = "...", groups = ["com.acme", "com.acme.*"] }`, serves only
the groups its patterns name: `com.acme` is that group, `com.acme.*` the groups
below it (not `com.acme` itself), and there is no other wildcard.

Exclusivity is always on. A group that some repository's `groups` name is looked
up only in the repositories that name it, in declaration order, and in no other,
Maven Central included. A group no repository claims is looked up in the
repositories without `groups`, Central last among them. That closes the
dependency-confusion hole, where an extra public repository listed first can
answer for an internal group, and saves a 404 per artifact per extra repository.
There is no separate switch like Gradle's `exclusiveContent`: a filter that
other repositories could still answer behind would leave the hole open.

`groups` count toward `manifest-checksum`. An unknown key in the long form is an
error, not a warning, since a misspelt `groups` would silently open the
repository to every group. Mirrors (§8.5) still apply to the URL, and
credentials go by the repository's name. When nothing may be asked for a group,
the error says so; when a filter decided where jrs looked, the "could not find"
error says that too.

### 8.8 Local jars

`name = { path = "libs/driver.jar" }`, in any of the dependency tables, takes a jar
kept in the project as it is: no POM, no transitive graph, no mediation. It has
no coordinate, so its key is a name of its own (letters, digits, `.`, `-` and
`_`), which `jrs tree`, `jrs tree --why` and `jrs remove` use. The path is
relative to the project root and may not leave it; `version`, `classifier` and
`exclusions` do not go with it. `compile-only` and `runtime-only` apply as to
any dependency, and in `[dev-dependencies]` the jar is on the test classpath,
in a test suite's table on that suite's. On
a classpath, local jars come after the declared coordinates and before the
transitive ones, sorted by name.

`jrs.lock` records the relative path and a `sha256` pin (§4.4). The jar is
hashed on every build — unlike a cached jar, the file can change under the same
name, and a checked-in jar is small — and one that no longer matches its pin
fails the build with exit `1`, naming the file: the pin is an integrity check,
not a record that follows the file. `jrs update` pins the new bytes, and so does
any other change that re-resolves (a changed dependency table, `jrs add`). A
missing jar, or a directory, is a manifest error, exit `2`. `jrs outdated`
skips local jars, and `jrs verify` re-hashes them against their pins.

### 8.9 Managed versions

`[managed]` keeps versions for the whole graph in one place, which is what
Maven's `<dependencyManagement>` and Gradle's `platform()` and
`constraints { }` are for:

- `"group:artifact" = "version"` holds the artifact to that version wherever
  resolution reaches it, in place of the version any POM asks for (§8.2 step
  3). It puts nothing on a classpath: an artifact nothing depends on stays out.
- `"group:artifact" = { version = "...", bom = true }` imports a BOM: that
  POM's `<dependencyManagement>`, its own imports folded in, applies the same
  way. The BOM itself is not in the graph, and not in `jrs.lock`. A BOM
  entry's `<exclusions>` come with its version: wherever the artifact is
  reached, declared or transitive, what they name is not walked below it, as
  Maven and Gradle's dependency management do (Spring Boot's BOM keeps
  `protobuf-java` out from under `mysql-connector-j`). An entry the table
  itself, or an earlier BOM, overrides brings no exclusions.
- The table's own entries come first, then each BOM in declaration order, and
  the first to name an artifact wins, as the first import does in Maven. A key
  names no classifier: a managed version covers every classifier of its
  `group:artifact`. A version is exact; a range is a manifest error.
- A dependency in either table may leave its version out, as `{}` or a long
  form without `version`, and take it from here. With no BOM in the table, a
  dependency it does not name is a manifest error, exit `2`. With one, whether
  it covers the dependency is only known once the BOM is read, so a dependency
  nothing covers fails resolution, exit `1`, naming it.
- A version written in `[dependencies]` still wins for its own dependency. The
  implied runtime libraries (§7.7) are written at their compiler's version, so
  they win too.
- The compilers' and the tasks' tool graphs (§7.6, §7.7) are resolved
  without it.

`[managed]` feeds `manifest-checksum` (§4.4). `jrs tree` marks a package at its
managed version `(managed)`, `jrs outdated` checks every entry, a BOM like any
other, and `jrs add` leaves the version out of whatever `[managed]` covers. A
jrs older than the table warns that it does not know it and refuses a
dependency without a version; a project that relies on it can say so with
`project.jrs-version` (§4.3).

### 8.10 Platform classifiers

A library with native code publishes one jar per platform, by classifier:
Netty's transports and `netty-tcnative`, among others, which a Maven build
picks with `os-maven-plugin`'s `${os.detected.classifier}`. In a dependency's
classifier, `{os-classifier}` stands for the host's, in that plugin's
spelling: `<os>-<arch>`, with `osx`, `linux`, `windows`, … and `x86_64`,
`aarch_64`, `x86_32`, `ppcle_64`, …; any other brace in a classifier is a
manifest error. `JRS_OS_CLASSIFIER` set to a classifier takes the host's
place, to package for another platform.

The placeholder is part of the coordinate: the graph, `jrs tree` and
`jrs.lock` hold it unexpanded, so the lockfile is the same on every machine,
and only a file name — the cache path, the download, the jar in `lib/` —
expands it. Such a jar has no `checksum` in `jrs.lock`, since another
platform downloads another file; the repository's own checksum is still
verified on download, `jrs verify` passes over it under `-v`, and a build
cache key takes the jar's content hash. The SBOM (§9.10) names the host's jar.
A library that spells its platforms otherwise (JavaFX, LWJGL) is declared with
the classifier written out.

### 8.11 Licences

`jrs licenses` lists every package of the graph that has a jar — `--runtime`,
only those on the runtime classpath — with the `<licenses>` of its POM. A POM
that declares none inherits its parent's, as in Maven's model, so the
`<parent>` chain is followed until one does. A licence is shown by its SPDX
identifier when its name or URL is one of the common licences' usual
spellings in Maven Central (`The Apache Software License, Version 2.0` is
`Apache-2.0`), and by its name otherwise; jrs never guesses beyond that. A
package that declares none is listed as such and warned about; a local jar
has no POM to declare one. Nothing fails: what a project accepts is a policy
jrs does not hold. It reads POMs only, from the cache where they are.

### 8.12 Vulnerability audit

`jrs audit` checks every package of the graph that has a jar — `--runtime`,
only those on the runtime classpath — against [OSV](https://osv.dev), the
database that carries the GitHub advisories and NVD's for the Maven
ecosystem. It is the one command that talks to a host that is not a Maven
repository besides `jrs self`, and it says so: the phase line names the URL.
What it sends is what `jrs.lock` pins, `group:artifact` and a version per
package, and nothing about the project itself.

- One `POST /v1/querybatch` asks about the whole graph (in batches of 1000)
  and answers with advisory IDs; a package whose answer has a next page is
  asked again with `/v1/query`. `GET /v1/vulns/<id>` then reads each
  advisory, `jobs` at a time, for its aliases, summary, the GitHub rating
  (`database_specific.severity`) and the `fixed` events of the ranges that
  name the package. A jar with a classifier is asked about once, with its
  version.
- Each advisory is a row: the dependency, the ID with its first CVE alias,
  the severity, the lowest fixed version past the current one, and the
  summary. Nothing is cached, since an advisory published since the last run
  is what the command is for.
- An advisory not ignored fails the command, exit `1`, so CI can gate on it.
  `--ignore <id>` (repeatable) accepts one by its ID or any alias; an ignore
  that matches nothing is warned about. What a project accepts for good is
  its CI configuration's business, not the manifest's: `jrs.toml` holds no
  list of accepted advisories.
- A local jar (§8.8) has no coordinate and is warned about. Compilers and
  tool graphs (§7.6, §7.7) are not audited: they run at build time and ship
  nothing.
- `audit.url` in the user configuration (§8.5), or `JRS_AUDIT_URL`, points
  it at an OSV-compatible mirror; the proxy settings apply. A failure to
  reach the API, or an answer that is not OSV's, is an error rather than an
  empty report: a silent pass would be worse than none.

---

## 9. Packaging

### 9.1 Thin jar (`jrs package`)

- Zip `target/classes/**` into `target/<name>-<version>.jar`.
- Generate `META-INF/MANIFEST.MF`:
  ```
  Manifest-Version: 1.0
  Created-By: jrs <version>
  Main-Class: <project.main-class>        # if set
  Class-Path: <space-separated dep jars>  # if set
  <[package.manifest] attributes>         # in declaration order
  ```
- Deterministic output: entries sorted, fixed timestamps, so repeated builds
  are byte-identical.
- `[package.manifest]` adds main attributes after jrs's own, in declaration
  order, so the jar stays byte-identical: `Implementation-Title`,
  `Automatic-Module-Name`, `Premain-Class`, `Add-Opens` and the like. Names
  follow the jar specification — an ASCII letter or digit, then letters,
  digits, `-` and `_`, at most 70 bytes — and are case-insensitive. The
  attributes jrs writes itself (`Manifest-Version`, `Created-By`,
  `Main-Class`, `Class-Path`) and `Name`, which starts a per-entry section,
  are refused with a manifest error naming the key. Values are one line and
  may use `{project.name}` and `{project.version}`. Every header is wrapped at
  72 bytes with continuation lines. `Implementation-Version` is not defaulted
  to `project.version`, since that would change the bytes of every existing
  jar; `Implementation-Version = "{project.version}"` sets it. The portable
  and fat jars get the same attributes.
- The `Class-Path` names the runtime classpath: `compile-only` jars are left
  out of it, as they are left out of `jrs run`, a fat jar and `lib/`.
  `runtime-only` jars and local jars are in all four.

### 9.2 Fat jar (`jrs package --fat`)

- Unpack every runtime dependency jar into a staging dir, then jar the result.
- Merge/conflict rules:
  - `META-INF/MANIFEST.MF` from dependencies is dropped.
  - `META-INF/services/*` entries are **concatenated**, not overwritten —
    getting this wrong silently breaks `ServiceLoader`.
  - Groovy extension-module descriptors
    (`META-INF/groovy/org.codehaus.groovy.runtime.ExtensionModule`, and the
    legacy copy under `META-INF/services/`) are **merged** into one at the
    `META-INF/groovy/` path, the union of every module's `extensionClasses`
    and `staticExtensionClasses`. First-wins would keep one Groovy module's
    extension methods and silently drop the rest.
  - Spring's registries are merged too, since an overwrite loses
    auto-configuration without an error: `META-INF/spring.factories` key by
    key, each key once with the union of every copy's comma-separated values;
    `META-INF/spring/*.imports` as the union of their lines, comments and blank
    lines dropped; `META-INF/spring.handlers`, `spring.schemas` and
    `spring.tooling` concatenated like service files (Maven Shade's
    `AppendingTransformer`), so a key two jars share resolves as it does on the
    unpacked classpath, to the later copy. First seen comes first throughout.
  - In every merge the project's own copy comes first, then each dependency's
    in classpath order: a project's own service file is merged, not replaced.
  - Signature files (`META-INF/*.SF`, `*.DSA`, `*.RSA`) are dropped, since the
    merged jar invalidates them. So are the dependencies' module descriptors
    (`module-info.class`, and under `META-INF/versions/<n>/`): the merged jar
    is none of those modules, and `kotlin-stdlib` and `kotlinx-coroutines`, for
    two, both ship one.
  - Duplicate classes: first wins, with a warning naming both sources. A
    package can instead be moved out of the way with `[package.relocate]`
    (§9.9).
- Requires `project.main-class`; error out clearly if it is missing.

### 9.3 Portable layout (`jrs package --portable`)

A thin jar's `Class-Path` points into the local cache, so it runs only on the
machine that built it. The portable layout copies the runtime dependencies
into `target/lib/` and writes relative `lib/<file>` entries, so the jar and its
`lib/` ship together. `target/lib/` is emptied first. Jars keep their file
names, except when two share one — the same artifact name in two groups — in
which case both are prefixed with their group.

### 9.4 Runtime images (`--jlink`, `--jpackage [type]`)

Both are JDK tools, so jrs only drives them:

1. `jdeps --print-module-deps --ignore-missing-deps --multi-release <release>`
   over the application jar and every runtime dependency. `jdeps` does not
   read `@argfiles` — handed one, it warns and succeeds with an empty answer
   — so the jars go on the command line, in batches that fit the OS limit.
   `package.add-modules` is added, for modules only reached by reflection or
   `ServiceLoader`.
2. `--jlink`: `jlink --add-modules <those> --strip-debug --no-header-files
   --no-man-pages` into `target/image`. The application goes under `app/`, and
   launchers go at `bin/<name>` and `bin/<name>.bat`. Each launcher runs the
   image's own `java` with `$JAVA_OPTS`, `run.jvm-args`, then
   `-jar app/<jar>`.
3. `--jpackage`: `jpackage` with the same modules, the staged application,
   `run.jvm-args` as `--java-options`, and an `--app-version` taken from the
   version's leading numbers. It writes into `target/jpackage`. The type is
   jpackage's own and passed through unchecked, since jpackage knows what the
   platform can build.

The image is built from the portable layout, or from the fat jar with `--fat`.
Both need `project.main-class`. `--dist` (§9.6) can be given with either, and
ships the same jar.

`run.java-agents` go into both, ahead of `run.jvm-args`: the launchers pass
`-javaagent:` with the agent's jar under `app/lib/`, and jpackage gets
`-javaagent:$APPDIR/lib/<file>`, which its launcher expands. A pinned agent
(§4.4) is in no `lib/`: it is staged in `app/agents/` (`$APPDIR/agents/`), and
`jdeps` reads it with the application's jars, so the runtime has
`java.instrument` and whatever else the agent needs. An image of the fat jar
has no graph agent's jar left to point at, so an agent named by
`group:artifact` with `--fat` is a manifest error; a pinned one goes in as
it does beside a thin jar. `run.env` and `run.cwd` belong to `jrs run` and do
not go into an image.

### 9.5 Sources and Javadoc jars (`--sources`, `--javadoc`)

`--sources` writes `target/<name>-<version>-sources.jar` from every main source
root — Java's and each turned-on language's — and the `source-outputs` of the
`pre-compile` tasks, so generated code is in it too. Each file sits at its path
relative to its root. `--javadoc` runs `jrs doc` (§7.4), once per invocation
however it is reached, and jars `target/doc` into
`target/<name>-<version>-javadoc.jar`; `javadoc` runs with `-notimestamp`, so
its pages carry no date. In a Scala or Groovy project the jar holds Scaladoc or
Groovydoc, which is what a repository expects under that name. Groovydoc runs
with `-notimestamp -noversionstamp`, and both scaladocs write the same pages
from the same classes. Both jars use the deterministic jar writer, carry only
`Manifest-Version` and `Created-By`, and combine with every other flag.

### 9.6 Distribution archives (`--dist`)

Gradle's `installDist` and `distZip` in one. The portable layout — or the fat
jar alone, with `--fat` — is staged in `target/dist/<name>-<version>/` with the
launchers `bin/<name>` (sh) and `bin/<name>.bat`, then zipped into
`target/<name>-<version>.zip` under a top-level `<name>-<version>/`. A launcher
finds the distribution from its own location and runs `$JAVA_HOME/bin/java`
when `JAVA_HOME` is set, the `java` on `PATH` otherwise, with `$JAVA_OPTS`,
`run.java-agents` (from `lib/` or `agents/`, as in §9.4), `run.jvm-args`, then `-jar <jar>` and the program's arguments; it says which it
looked for when there is none. The zip is deterministic like the jars: entries
sorted, the fixed 1980 timestamp, mode `0755` for `bin/<name>` and `0644` for
everything else. Zip only, since tar.gz would need a crate. `--dist` requires
`project.main-class`, and combines with `--jlink` and `--jpackage`.

### 9.7 Native images (`--native-image`)

`native-image` is a tool in a GraalVM JDK's `bin/` (`native-image.cmd` on
Windows), so jrs drives it the way it drives `jlink`. The JDK in use must be
GraalVM: without `native-image` beside `javac`, `--native-image` fails before
anything is built, with a toolchain error saying how to select one (§7.1). The
classpath (`target/classes`, then the runtime dependencies),
`-o target/native/<name>`, `package.native-image-args` and `project.main-class`
go into `target/.jrs/native-image.args`. `target/native` is emptied first, and
`native-image`'s output is passed through verbatim. The reachability metadata
that libraries ship under `META-INF/native-image/` is read by `native-image`
itself; jrs does not download the shared metadata repository the Gradle plugin
uses.

### 9.8 Obfuscation (`--obfuscate`)

`[obfuscate]` turns obfuscation on; `jrs package --obfuscate` runs it. It is
opt-in, and the plain jar is unaffected. The obfuscator is ProGuard, resolved
from Maven Central as an isolated tool graph (`com.guardsquare:proguard-base`,
entry point `proguard.ProGuard`) and pinned in `jrs.lock` as a `[[tool]]` named
`obfuscator`, exactly as a compiler is (§7.7): the graph is pinned whenever
`[obfuscate]` is present, so the lockfile is stable whether or not the flag is
passed, and downloaded when `--obfuscate` first reaches it. jrs shells out to
ProGuard and never rewrites class files itself.

Obfuscation runs after the jar is assembled, over that jar, so it composes with
the fat-jar merge rules (§9.2) rather than redoing them. jrs writes a ProGuard
configuration to `target/.jrs/obfuscate.pro` and runs `java -cp <graph>
proguard.ProGuard @obfuscate.pro` on the project's JDK; the launcher leaves the
trailing `@file` for ProGuard, since it follows the main class (§5.3). ProGuard
writes a new jar that jrs renames over the input, so an interrupted run leaves
the plain jar intact, and its output is passed through verbatim.

The configuration keeps `project.main-class` (the entry point the JVM launches
by name) and every class named in a `META-INF/services/` file (the
`ServiceLoader` providers), so reflection and `ServiceLoader` still resolve;
`obfuscate.keep` adds any other names a framework looks up, and
`obfuscate.proguard-args` passes flags through for anything else. jrs disables
shrinking and optimization (`-dontshrink`, `-dontoptimize`), so nothing is
removed or reordered — only names change and debug information is stripped, and
the program behaves and times as the plain jar does. The JDK's modules are the
library path; the dependency jars join it unless a `--fat` jar already holds
their classes.

### 9.9 Relocation (`[package.relocate]`)

`[package.relocate]` maps a package to a new name, and `jrs package --fat`
moves it — the package and every package under it — throughout the fat jar:
its classes and resources move to the new name, and every reference to them,
from the project's classes and from every dependency's, is rewritten to match.
This is Maven Shade's relocation, for a jar that will share a classpath with
someone else's copy of a library: an agent, a plugin, a job submitted to a
cluster. The thin and portable jars leave their dependencies outside, so
relocation does not apply to them, and `jrs package` without `--fat` warns when
the table is present. `jrs run` and `jrs test` run the unrelocated classpath.

```toml
[package.relocate]
"com.google.common" = "com.example.shaded.guava"
"org.slf4j" = { to = "com.example.shaded.slf4j", exclude = ["org.slf4j.impl.*", "org.slf4j.Marker"] }
```

- `from` and `to` are package names, dot-separated Java identifiers in ASCII;
  neither may be in `java.*`, and they may not be the same. `exclude` names the
  classes (their nested classes with them) and the packages, written
  `<package>.*` (their subpackages with them), under `from` that stay where
  they are. Where two relocations overlap, the more specific `from` wins.
- A class is relocated by rewriting its constant pool and nothing else. Every
  name a class file holds — its own, its superclass's, a descriptor, a generic
  signature, an annotation's type, a string constant — is a `CONSTANT_Utf8`
  entry, and every other structure refers to those entries by index. Only the
  entries' contents change, never their number or order, so every index stays
  valid and the bytes after the pool are copied through untouched.
- Within an entry, a name is recognised where one can start: at the start (an
  internal name, a class name in a string constant, a resource path with or
  without its leading `/`), or after the `L` that opens a class type in a
  descriptor or signature. It matches when it lies in or under the package:
  `com.google.common` covers `com.google.common.base.Strings`, but neither
  `com.google.commonx.Foo` nor a class named `com.google.common`.
- Entries move with their package, under `META-INF/versions/<n>/` as well. A
  `META-INF/services/` file follows the interface it is named for, and the
  class names in it, in Spring's registries and in Groovy's extension-module
  descriptors are relocated once they are merged (§9.2). `Main-Class` moves
  with its package.
- A relocated class that lands on an existing name is a duplicate class
  (§9.2): first wins, with a warning. A `.class` entry relocation cannot read —
  a bad magic number, a constant-pool tag no JVM defines, a name that would
  outgrow the 65535 bytes an entry holds — fails the build rather than ship a
  jar the JVM would reject.
- Not rewritten: a class name inside a longer string constant, any other
  resource's contents, and Kotlin's packed `@Metadata` strings. Shade has the
  same limits.

Relocation needs no tool and no crate: it is the one place jrs rewrites class
files, and all it touches is names.

### 9.10 SBOM (`--sbom`)

`jrs package --sbom` writes `target/<name>-<version>-cyclonedx.json`, a
CycloneDX 1.5 JSON document of what the package ships: the project as
`metadata.component` (an `application` with a main class, a `library`
otherwise), jrs as the tool, and a component for every package on the runtime
classpath and every runtime local jar, with

- its package URL as `bom-ref` and `purl`: `pkg:maven/<group>/<artifact>@<version>`,
  a classifier as a qualifier (the host's, for `{os-classifier}`, §8.10) and
  `type=pom` for a POM-packaged node;
- its checksum, `SHA-1` or `SHA-256`, the one `jrs.lock` pins, or the jar's
  own SHA-256 where nothing is pinned;
- its licences (§8.11): an SPDX `id` when there is one, a `name` otherwise,
  and the URL;
- and the graph, as `dependencies`: the project on its direct dependencies,
  and each package on the runtime packages it depends on.

`json.rs` writes it, as it writes `jrs metadata`. It holds no timestamp and no
serial number, so the same inputs write the same bytes (§9.2's determinism).

---

## 10. Testing

### 10.1 Testing jrs itself

- **Unit tests** per module: manifest parsing, coordinate parsing, POM parsing
  (against checked-in fixture XML), version comparison, conflict mediation,
  classpath ordering.
- **Output tests** render `ui/` into an in-memory buffer with a fixed terminal
  width and a frozen clock, so both the plain transcript and a sequence of
  animation frames can be snapshot-asserted without a TTY. Width truncation and
  the ASCII fallback get their own cases — they are exactly the paths a
  developer on a Unicode terminal never exercises by hand.
- **Integration tests** in `tests/`: fixture Java projects under
  `tests/fixtures/`, each built end to end through the library API.
  Network-dependent tests are gated behind a feature flag or run against a
  local file:// repository fixture so CI stays hermetic.
- CI (`.github/workflows/rust.yml`) runs `cargo build` + `cargo test` on Linux,
  macOS and Windows with a JDK from `actions/setup-java`, and the network tests
  on Linux.

### 10.2 Running the user's tests (`jrs test`)

- v1 targets **JUnit 5** via the JUnit Platform Console Launcher, resolved as
  an internal dependency when the user's `dev-dependencies` include
  `junit-jupiter`.
- Compile `src/test/java` against `target/classes` + main classpath +
  dev-dependencies, output to `target/test-classes`.
- Launch:
  ```
  java -cp <test classpath> org.junit.platform.console.ConsoleLauncher \
       --select-class-path target/test-classes --details=tree
  ```
- Pass the launcher's exit code through: non-zero → `jrs test` exits `1`.
- Filtering (`jrs test --filter <pattern>`) maps to `--include-classname`.
- `--include-tag` / `--exclude-tag` pass straight through. `--method
  <class#method>` becomes `--select-method` and replaces the class-path scan,
  since the launcher refuses to combine the two.
- Reports: `--reports-dir target/test-reports` (emptied first), so JUnit XML
  lands where CI systems look for it.
- The launcher follows the resolved graph first: the version of the
  `junit-platform-engine` there. That is how Spock, Kotest and ScalaTest,
  which bring the platform themselves, get a launcher their engine agrees
  with. Otherwise it follows the declared Jupiter version: `5.x.y` →
  platform `1.x.y`; from JUnit 6 on, the two are the same. A project with only
  `junit:junit`, declared or brought in (as MUnit brings it), gets a fixed 1.x
  launcher. Its bundled Vintage engine runs JUnit 4 tests, and with both
  declared, both kinds run.
- The launcher goes last on the test JVM's classpath, so the project's own
  JUnit jars win — except the launcher's own parts (`junit-platform-launcher`,
  `-console`, `-reporting`), which it bundles at its version. A copy the graph
  brings in, as `kotlin-test-junit5` brings an older `junit-platform-launcher`,
  is left off, since it would shadow the launcher's classes.
- When any test source is not Java, the default `--include-classname` is the
  launcher's own pattern plus `.*Spec` and `.*Suite`, the names Spock, Kotest,
  ScalaTest and MUnit classes carry; without them those classes do not run at
  all. `--filter` still replaces it, and a Java-only project keeps the
  launcher's default.
- `test.jvm-args` go before `-cp`.
- `test.java-agents` named by `group:artifact` are looked up in the resolved
  graph, anywhere on the test classpath; one named with a version is its own
  pinned jar (§4.4), on no classpath. They go ahead of JaCoCo's agent as
  `-javaagent:<jar>`; under `--debug`, the JDWP agent goes first of all. An
  agent the graph does not hold is a manifest error that says to add it as a
  dependency or to name it with its version. `test.env` is added to the
  environment the test JVM inherits.
- Coverage (`jrs test --coverage`) uses JaCoCo, resolved as an internal
  dependency like the launcher:
  - The agent (`org.jacoco.agent`, classifier `runtime`) goes on the test JVM
    as a `-javaagent`, recording to `target/jacoco.exec`.
  - The CLI (`org.jacoco.cli`, classifier `nodeps`) then writes HTML and
    `jacoco.xml` into `target/coverage`, reading every main source root, so
    Kotlin, Scala and Groovy files show too.
  - The line and branch totals are read back out of the XML for the summary.
  - A failing run still gets its report.
- An HTML page, `target/test-reports/index.html`, is written beside the XML
  after every run that left XML, a failing one included, and `jrs test`
  prints its path. It is built from the XML alone — hand-written, no script,
  no external resource, every string escaped — so the same reports give the
  same bytes: one row per class with its counts and time, the classes with
  failures first and unfolded with each failure's stack trace, the rest
  folded.
- `--rerun-failed` reads the last run's XML, retries folded in, and selects
  what is still failing. A test whose unique ID (recorded in the XML's
  `<system-out>`) ends in a `[method:…]` segment becomes `--select-method
  Class#method(params)`: a nested class by its binary name `Outer$Inner`, the
  parameter types from the unique ID. Anything else with a unique ID — one
  invocation of a parameterised test, one dynamic test, a Vintage test,
  another engine's test — is selected with `--select-unique-id`, and a case
  with no unique ID selects its whole class with `--select-class`. No reports
  at all is a usage error (exit `2`), since a run that wrote none did not
  pass; reports without a failure print "no failed tests to rerun" and exit
  `0`. It conflicts with `--filter`, `--method`, the tag flags and `--watch`.
- `--fail-fast` stops at the first failure. The launcher has its own
  `--fail-fast` from JUnit 6 (platform 6.0) on, and gets it. No 1.x launcher
  has one (1.14 included), and the tree it prints by default appears only once
  the whole run is over. So from 1.10 on jrs asks it for its test feed
  (`--details=testfeed`) instead, which reports each test as it starts and
  finishes, and kills the launcher when the test after the first failure
  starts, with the failure and its stack trace already passed through. That
  run has no summary block, so its counts are jrs's own, and no XML report or
  HTML page, which jrs says in a warning. A launcher before 1.10 has no test
  feed either, so there `--fail-fast` is ignored with a warning and every test
  runs. A run stopped early is not retried.
- `test.retries = n` (or `--retries n`) runs what is still failing again, up
  to `n` times. Each attempt is a fresh launcher that selects the failures
  the way `--rerun-failed` does and writes its XML into
  `target/test-reports/retry-<n>/`, leaving the first attempt's XML where it
  was. A test that passes on a retry is flaky: a `Flaky` line names it, the
  `Finished` line counts it apart from `passed`, and the page marks it. The
  run exits `0` if everything passed in the end, as with Gradle's test-retry
  plugin. The coverage agent appends to the first attempt's data. Under
  `--debug` there are no retries: each would be a JVM waiting for a debugger
  again.
- `jrs test` runs only the test classes a change reaches (test impact
  analysis, `compile/impact.rs`). A run records every file in the class
  directories on the test classpath, with its hash, in
  `target/.jrs/test.tested` (`suite-<name>.tested` for a suite), and a
  digest of the rest of what the outcome depends on: the JVM's arguments and
  environment, the launcher, and each jar by its size and modification time.
  The next run compares. When only classes changed, it reads every class
  file's constant pool (`abi::class_info`) and selects the top-level test
  classes that reach a changed class through the project's own classes, as
  a lookahead `--include-classname` pattern in front of the usual one, as a
  fork's is. Anything else runs every test class, since a skipped test that
  would have failed is a wrong result: no record, different settings, a
  changed resource, a class added or removed, a class that cannot be read, a
  Groovy class (its calls dispatch at run time), and a changed class that no
  test class reaches, since only something that finds classes by name can
  load it. A test class whose reach includes a reference to Spring's,
  Micronaut's or Quarkus's test support, Ktor's test host, the JUnit suite
  engine, Cucumber, ArchUnit, Reflections, ClassGraph, `ServiceLoader` or
  `java.lang.reflect` runs on every change. Nothing reached prints a
  `Testing` line saying so and runs nothing. A run records the classes that
  failed or were flaky, by its XML, or every class it ran when the XML cannot
  say, and the next run runs those as well. `--all`, `--coverage` and
  `--debug` run everything and still record; `--filter`, the tag flags,
  `--method` and `--rerun-failed` run what they select and neither read nor
  write the record. Gradle reruns a test task whole or skips it; selecting
  tests is Develocity's paid Predictive Test Selection.
- A whole run that passed may stand for a later one through the build cache
  (§7.8): when the class directories hash the same as a stored run's, with
  the same settings, its reports are put back and the JVM is not started.
- `test.share-classes = "archive"` maps the dependency jars' classes into the
  test JVM from a class-data-sharing archive, as the compilers' are (§7.2),
  and `true` does before JDK 25. CDS
  refuses to dump a classpath holding a non-empty class directory, and lets
  a run append to the classpath it was dumped with but not change what
  comes first, so the JVM's own `-cp` holds the jars alone — dependencies,
  then the launcher — and the class directories go to the launcher's
  `--class-path`:
  ```
  java [agents] [jvm-args] -XX:SharedArchiveFile=… -cp <jars>:<launcher> \
       ConsoleLauncher execute --class-path target/test-classes:target/classes \
       --scan-class-path target/test-classes …
  ```
  The launcher loads those in a class loader of its own whose parent is the
  JVM's, and makes it the thread's context loader. That makes delegation
  parent-first: a class or resource a class directory shares with a jar is
  found in the jar. So before it uses the layout, jrs lists every file in
  the class directories and every jar's entries, and any name in both —
  outside `META-INF/`, and other than `module-info.class` — keeps the usual
  layout for that run, with a `-v` line naming it and where it is. Each
  jar's entry list is cached in `<cache>/cds/entries/`, keyed by its size
  and modification time, so after the first run the check costs a walk of
  `target/`. Order-sensitive registries (`META-INF/services/*`,
  `spring.factories`) cannot be checked by name — the project's entries come
  after the jars' — and code that reads `java.class.path` rather than the
  context loader no longer sees the class directories; that is why the key
  is opt-in.
- The test archive is `<cache>/cds/test-<project>-<deps>.jsa`: `<project>`
  hashes the manifest's path and the suite (`test` or `suite-<name>`),
  `<deps>` the JVM's `-cp` entries by path, size and modification time, the
  JDK by its home and module image, and the JVM flags that change what is
  archived (`-javaagent`, `-XX:`). A new one deletes the project's older
  ones, so dependencies that change daily do not fill the cache. A run in
  one JVM without an archive dumps one into a temporary file, renamed into
  place once the JVM has run, whether the tests passed or not; a JVM that
  did not get as far as the launcher while dumping runs again without the
  flags. Forks read an archive; when there is none yet, the first fork
  dumps it while the others map nothing, and it goes in place once that
  fork has run, so a suite that always forks still gets one. `-Xlog:cds*=off` keeps the
  JVM quiet about an archive it cannot map. A class whose bytes changed
  since the dump is loaded from its file, never from the archive. A
  `--debug` or `--coverage` run, a run with `test.java-agents`, and one whose
  `test.jvm-args` hold CDS flags of their own share nothing and keep the
  usual layout.
- `test.share-classes = "aot"` uses JEP 483's AOT cache instead, on JDK 24
  and later (`<cache>/cds/test-<project>-<deps>.aot`; an older JDK gets the
  dynamic archive), and so does `true` from JDK 25, where the cache keeps
  method profiles too and starts a suite 17–20% faster than the archive
  (`specs/TEST_JVM_BENCHMARK.md` §7.2). It has the same classpath rule, and also keeps classes
  linked and, from JDK 25, method profiles. It is made in two steps, both
  jrs's: the test run records what it loaded (`-XX:AOTMode=record`, with the
  VM's own output turned off by `-XX:-DisplayVMOutput`, since the recording
  run says so on stdout between the tests' lines), and once the run is over
  jrs assembles the cache from that record (`-XX:AOTMode=create`) in a JVM
  whose output it drops. JDK 25's one-step `-XX:AOTCacheOutput` is not used:
  it prints its progress into the test output whatever the logging. A run
  that cannot map the cache runs without it, silently. A run that passed
  and whose record cannot be assembled into a cache — Mockito's inline mock
  maker appends to the boot class path as the tests run — leaves
  `<cache>.unassembled` beside where the cache would go, and from then on
  that key gets the dynamic archive instead, rather than recording again on
  every run. Whether sharing becomes the default is decided by measurement
  on the corpus
  (`specs/TEST_JVM_BENCHMARK.md`, `cargo bench --bench test_jvm`).
- `jrs test --shard <i>/<n>` runs the `i`-th of `n` slices of the test
  classes, so CI can spread one suite over `n` machines. The slices are dealt
  as forks are without times — the top-level classes in name order, every
  `n`-th to each — and depend on nothing else, never on `test.times` or the
  last run's selection, which differ from machine to machine; `n` shards of
  one commit run every class once. The slice becomes the run's
  `--include-classname` (a lookahead in front of `--filter`, as a fork's) and
  its whole: what a change reaches is narrowed to it, its build-cache key holds
  it, and its record is `test-shard-<i>-of-<n>.tested`, so two shards run in
  one checkout do not take each other's runs for their own. A shard with no
  classes says so and exits `0`. `--method` and `--rerun-failed` select
  across the whole suite, so they are refused with it.
- `test.forks = n` (or `--forks n`) splits a class-path scan among `n`
  launchers run at once, Gradle's `maxParallelForks`. Unset, jrs runs one
  launcher per 8 top-level test classes, up to half the available cores, and
  at least one; `forks = 1` keeps one. jrs lists the top-level classes in
  `target/test-classes` and deals them out. Each class's time in the last
  run's XML is kept in `target/.jrs/test.times`; the classes with a time go
  first, slowest first, each to the launcher with the least time so far, and
  the rest follow in name order, each to the launcher with the fewest
  classes, which without any times is every `n`-th class to each. Ties go to
  the earlier launcher, so the same classes and times split the same way. Each still scans, with one `--include-classname`: a
  lookahead naming its classes, nested ones included, in front of `--filter`,
  the pattern for the project's languages, or the launcher's own. It cannot
  be `--select-class`, since the launcher adds every selected class to its
  class-name patterns, and a class `--filter` leaves out would run. Each
  launcher writes its XML into `fork-<k>/`, which jrs moves up as
  `TEST-<engine>-fork-<k>.xml`, so the first attempt's reports stay in one
  directory. The counts are added up; the live counter follows all of them;
  their output is held and passed through whole, launcher by launcher under a
  `Fork` line, once all have finished. The coverage agents append to one
  `jacoco.exec`, which JaCoCo locks for each write. Retries run in one
  launcher over what failed. An explicit selection (`--method`,
  `--rerun-failed`), `--fail-fast`, which stops the whole run, and `--debug`,
  which waits for one debugger, run in one JVM. There is no `forkEvery`: each
  JVM runs its whole share.
- `[test.suites.<name>]` declares a second set of tests with sources of
  their own, and `jrs test --suite <name>` runs it instead of the default
  ones: a compile unit `suite-<name>` into `target/suites/<name>/classes`,
  whose classpath is the default test classes, the main classes, the test
  classpath and the suite's own dependencies, and whose fingerprint holds the
  API of both class directories; its resources synced beside it; one launcher
  run with the suite's own `jvm-args`, `env`, `forks` and `retries`
  (`test.java-agents` and JaCoCo still apply), reporting into
  `target/suites/<name>/test-reports`.
- `[test.suites.<name>.dependencies]` is the suite's own table, Gradle's
  `e2eImplementation`, which `extendsFrom testImplementation` as it does there:
  the entries of `dependencies.*` (§4.2), a version left out for `[managed]`,
  a local jar (§8.8) and, in a workspace, a member by `path`, but never
  `compile-only` or `runtime-only`, since a suite compiles and runs against
  one classpath. Its libraries join the project's one resolution and
  lockfile but land on the `suite` classpath (§8.2): the suite's and no
  other's, so not the default tests', not another suite's and not what is run
  or packaged. A test under `project.test-dir` that uses one does not
  compile, as in Gradle; a suite that does not name it does not run against
  it. A version the main sources or the default tests settled is not the
  suite's to change (§8.2). A member a suite names is built before the
  member that has the suite, as a `[dev-dependencies]` member is, with the
  same cycle error, and its classes go on that suite's classpath with what it
  depends on, and reach no member that depends on this one
  ([WORKSPACES.md §4](specs/WORKSPACES.md#4-module-dependencies)).
- `test.coverage-minimum = { line = 0.80, branch = 0.70 }` makes
  `jrs test --coverage` exit `1` when a project-wide total in `jacoco.xml` is
  below its minimum, and the error names both numbers. The counters are
  JaCoCo's: `instruction`, `branch`, `line`, `complexity`, `method` and
  `class`. The comparison is exact, in integers, and a counter with nothing to
  count (a project without a branch) meets any minimum, as in JaCoCo's own
  check. Failing tests are reported before a shortfall, and the `post-test`
  hook runs only when the tests pass and the minimums are met. Without
  `--coverage` there are no totals, and the key is ignored.

---

## 11. Migration from Maven and Gradle

The fastest way to get a project onto `jrs` is not to write `jrs.toml` by hand.
`jrs migrate` reads an existing `pom.xml` or Gradle build and emits an
equivalent manifest.

This is a **one-shot, best-effort translation**, not an ongoing compatibility
layer: it runs once, writes files, prints a report, and is then out of the
picture. The original build files are left untouched, so the project can keep
building with its old tool while the migration is evaluated.

### 11.1 CLI

```
jrs migrate [--from maven|gradle] [--dry-run] [--force] [--path <dir>]
```

| Flag | Effect |
| --- | --- |
| `--from` | Force the source build system; otherwise auto-detected. |
| `--dry-run` | Print the manifest that would be written; touch nothing. |
| `--force` | Overwrite an existing `jrs.toml` (default: refuse). |
| `--path <dir>` | Project root to migrate; defaults to the CWD. |

Detection order: `pom.xml` → Maven; `build.gradle` / `build.gradle.kts` →
Gradle; both present → error asking for `--from`; neither → exit `2` with a
message naming what was looked for.

Exit codes follow §5: `0` when a manifest was written (warnings do not change
this), `2` when detection or parsing fails.

### 11.2 Maven (`pom.xml`)

The POM parser from `resolve/pom.rs` is reused, so property interpolation,
parent chains and `<dependencyManagement>` already work.

| POM element | Manifest target |
| --- | --- |
| `<artifactId>` | `project.name` |
| `<version>` (own, after parent inheritance) | `project.version` |
| `maven.compiler.release` / `.source` / `<release>` | `java.source` |
| `maven.compiler.target` | `java.target` |
| `project.build.sourceEncoding` | `java.encoding` |
| `<sourceDirectory>`, `<testSourceDirectory>`, `<resources><directory>` | `project.source-dir`, `test-dir`, `resource-dir` — only when non-default |
| `<build><directory>` | `project.target-dir` |
| `<dependencies>` scope `compile` | `[dependencies]` |
| `<dependencies>` scope `runtime` | `[dependencies]`, as `runtime-only` |
| `<dependencies>` scope `test` | `[dev-dependencies]` |
| `<repositories>` | `[repositories]` |
| `<dependencies>` scope `system`, with a `<systemPath>` under `${project.basedir}` | a local jar (§8.8), `compile-only`, as Maven never packages it; a review line says so |
| `<dependencyManagement>` `<scope>import</scope>` | `[managed]` BOMs (§8.9); a dependency that gets no version from the POMs on disk is then written without one |
| `<dependencyManagement>` entries no declared dependency uses | `[managed]` versions; a declared dependency gets its managed version written out |
| `<parent>` `spring-boot-starter-parent`, not on disk | `[managed]` Boot's BOM, `spring-boot-dependencies` at the parent's version; `java.version` → `java.source`; `-parameters` in `java.javac-args` |
| `<repositories>` | `[repositories]` |
| `maven-compiler-plugin` `<release>`, `<source>`, `<target>`, `<compilerArgs>`, `<annotationProcessorPaths>`, in the plugin's configuration or its `default-compile` execution's, the execution's winning key by key | `java.source`, `java.target`, `java.javac-args`; processors as `compile-only` dependencies, with `-proc:full` from release 21 on. A `default-testCompile` execution's processors become `[dev-dependencies]`; its `<compilerArgs>` are reported, since one `javac-args` serves both units |
| `maven-jar-plugin` → `<mainClass>`, `maven-shade-plugin`'s transformer, `spring-boot-maven-plugin`'s `<mainClass>` or `start-class`; for Spring Boot, else the `@SpringBootApplication` class | `project.main-class` |
| `maven-jar-plugin` → `<archive><manifestEntries>` | `[package.manifest]`; `${project.version}` and `${project.artifactId}` become placeholders, any other property is reported |
| `maven-shade-plugin` → `<relocations>`, in the plugin's configuration or an execution's | `[package.relocate]` (§9.9): `<pattern>` → `<shadedPattern>`, `<excludes>` as classes and `x.*` packages (`x.**` too). `<includes>`, a `<rawString>` relocation and any other wildcard are reported; a review line says `jrs package --fat` builds the shaded jar |
| `exec-maven-plugin` executions | `[tasks]` and `[hooks]`: `exec` → a `run` task, `java` → `java @{classpath-argfile} <main>`, or a `main` task over the plugin's `<dependencies>` with `includePluginDependencies`; the `<phase>` → the hook at the same point ([TASKS.md §12](specs/TASKS.md#12-open-questions) item 5). With no execution, its `<mainClass>` → `project.main-class` |
| `<profiles>` a plain `mvn` build activates: each whose `<activation>` holds with no `-P` and no `-D` — its conditions all negated properties (`!skipDocs`) — else the `<activeByDefault>` ones | merged into their POM before anything is read, as Maven injects them, the profile dominant: properties by name, dependencies and repositories by key, plugins by key with `<configuration>` merged element by element, executions by `<id>`. A default profile gets a review line when another profile could activate on some machine and turn it off |
| `maven-surefire-plugin` `<argLine>`, `<systemPropertyVariables>` | `test.jvm-args` |
| `maven-surefire-plugin` `<forkCount>`, a number | `test.forks`, `1` included: unset, jrs picks its own number. A build with tests and no `<forkCount>` gets a review line saying so |
| `spotless-maven-plugin` `<java><googleJavaFormat>` / `<kotlin><ktfmt>`, `fmt-maven-plugin` | `format` and `format-check` tasks (`format-kotlin…` beside a Java formatter) over the formatter's own graph, at the `<version>` and `<style>` given; `format-check` in `hooks.post-compile` |
| `maven-checkstyle-plugin`, `maven-pmd-plugin`, `spotbugs-maven-plugin` | `checkstyle`, `pmd` and `spotbugs` tasks in `hooks.post-compile`, over the tool's own graph at the version among the plugin's `<dependencies>`: Checkstyle's `<configLocation>` (`sun_checks.xml` by default, read from Checkstyle's jar), PMD 7's `<rulesets>` (PMD's `quickstart` rules, reviewed, when the plugin's own default applies) |
| `cyclonedx-maven-plugin`, `org.codehaus.mojo:license-maven-plugin` | a review line pointing at `jrs package --sbom` / `jrs licenses` |
| `<classifier>${os.detected.classifier}</classifier>` | `{os-classifier}` (§8.10) |

Reported, not translated:

- `<modules>` are migrated into a workspace: a root `jrs.toml` and one per
  module, siblings' dependencies as path dependencies, and the parent's
  compiler settings and `<dependencyManagement>` in the root
  ([WORKSPACES.md §8.1](specs/WORKSPACES.md#81-maven)).
- A parent in a repository, other than `spring-boot-starter-parent`.
- A `system` scope outside the project, `<optional>`, and a `<type>` that
  does not go on a classpath.
- Any plugin other than `maven-compiler-plugin`, `maven-jar-plugin`,
  `maven-surefire-plugin`, `maven-shade-plugin`, `spring-boot-maven-plugin`,
  `exec-maven-plugin`, the formatters and checkers above and the language
  plugins of §11.6 — each is named in
  the report as unmigrated. An `exec-maven-plugin` execution jrs cannot
  translate whole (another phase, `<async>`, a property it cannot evaluate)
  is named on its own.
- Profiles a plain build does not activate — named only by `-P`, or waiting
  on a JDK, an OS, a file or a property that must be set — each with its
  condition: `jrs.toml` is one fixed configuration.
- A per-core `<forkCount>` (`1C`), which depends on the machine, and
  `<reuseForks>false</reuseForks>`, a fresh JVM per test class.

### 11.3 Gradle (`build.gradle`, `build.gradle.kts`)

Gradle build scripts are programs, so parsing them exactly would mean running
Gradle. jrs does not. Instead it does **line-oriented pattern extraction** over
the conventional declarative subset, and is explicit about the fact:

- `dependencies { }` entries of the form
  `implementation 'g:a:v'` / `implementation("g:a:v")` (also `api` →
  `[dependencies]`; `compileOnly` and `runtimeOnly` → `[dependencies]` as
  `compile-only` and `runtime-only`, and both of one library as a plain entry;
  `testImplementation`, `testRuntimeOnly` → `[dev-dependencies]`).
- `integrationImplementation`, `integrationApi`, `integrationCompileOnly` and
  `integrationRuntimeOnly` (and the old `integrationCompile` and
  `integrationRuntime`), named after the source set a `Test` task runs (below)
  → that suite's `[test.suites.<name>.dependencies]`, a `compileOnly` or
  `runtimeOnly` one as a plain entry, since a suite has one classpath; a
  `project(":x")` in a multi-project build becomes a member by `path` there
  too.
- `files('libs/a.jar')` and `fileTree(dir: 'libs', include: ['*.jar'])` with
  literal arguments → local jars (§8.8), named after their files. A `fileTree`
  is expanded to the jars it holds when jrs migrates, one entry each, with a
  review line, since a jar added there later needs an entry of its own. A
  closure, an `exclude`, or any include but `*.jar` and `**/*.jar` is reported.
- `group`, `version`, `rootProject.name` (also read from `settings.gradle`).
- `sourceCompatibility` / `targetCompatibility` /
  `java { toolchain { languageVersion = JavaLanguageVersion.of(n) } }`.
- `application { mainClass = "..." }` / `mainClassName`.
- `repositories { maven { url ... } }`; `mavenCentral()` is implicit. A
  `content { }` block's `includeGroup`, `includeGroupAndSubgroups` and
  `includeGroupByRegex` (when the regex names whole groups), and
  `exclusiveContent { forRepository { maven { url ... } } filter { ... } }`,
  become `groups` (§8.7). `groups` are exclusive, so a plain `content { }` block
  gets a review line. Module, version and exclude filters are reported.
- `environment` and `workingDir` on the `run` and `test` tasks, when literal
  (→ `run.env`, `run.cwd`, `test.env`; a `workingDir` on `test` is reported,
  as there is no `test.cwd`). A `-javaagent:` in `jvmArgs` is a path into
  Gradle's cache and is reported, except Mockito's recipe, which becomes
  `test.java-agents = ["org.mockito:mockito-core"]`.
- `maxParallelForks` on the `test` task, when literal → `test.forks`, `1`
  included, and without it a review line says that jrs splits a large suite
  among JVMs unless `forks = 1`. A
  computed value, usually worked out from `availableProcessors()`, is
  reported, and so is `forkEvery`: jrs never restarts a test JVM part of the
  way through its share.
- `processResources { filesMatching(...) { expand(...) } }` (also
  `tasks.processResources`, `tasks.named('processResources')`) →
  `[resources]`: the patterns as `expand` (a bare `expand` is `**`), and
  `expand(project.properties)` as `version`, `name` and the literal `group`
  and `description`; a map's literal and project entries carry over. `filter`
  and the rest of the block are reported.
- A `Test` task whose `testClassesDirs` is another source set's output →
  `[test.suites.<name>]`, the name the task's less a leading `test`, the
  directories from `sourceSets { }` or the `src/<set>/…` convention, the JVM
  flags from `tasks.withType(Test)` and the task itself. `dependsOn` on
  `build`, `jar`, `assemble`, `bootJar` or `shadowJar` → `hooks.pre-compile`
  (reviewed, since `jrs test` and `jrs run` now run it too); on `bootRun` →
  `hooks.pre-run`, dropped when `pre-compile` already has the task. The
  `jacoco` plugin's `toolVersion` → `test.jacoco-version`.
- `options.compilerArgs` in `compileJava { }` / `tasks.withType(JavaCompile)`
  → `java.javac-args`; `jvmArgs` in `bootRun { }`, `run { }` or
  `tasks.withType(JavaExec)` → `run.jvm-args`.
- `version = <expression>` that is not a literal or a variable jrs can follow
  (a property lookup, a git tag) is reported and defaulted to `0.1.0`, never
  read off the first string literal on the line.
- `jar { manifest { attributes(...) } }` (also `tasks.jar`, Kotlin's
  `mapOf(...)` and `attributes["..."] = ...`) with literal values →
  `[package.manifest]`; `version` / `project.version` → `{project.version}`,
  and a `Main-Class` attribute → `project.main-class`. Computed values and
  the attributes jrs writes are reported, as are `withSourcesJar()` and
  `withJavadocJar()`, which are the `jrs package --sources` / `--javadoc`
  flags rather than manifest keys.
- Managed versions (§8.9). `platform('g:a:v')` and `enforcedPlatform(...)`,
  also through a catalog, and `dependencyManagement { imports { mavenBom
  'g:a:v' } }` → `[managed]` BOMs; `dependencyManagement { dependencies {
  dependency 'g:a:v' } }` and `constraints { implementation 'g:a:v' }` →
  `[managed]` versions. With anything there, a dependency without a version
  (`implementation 'g:a'`, a catalog entry with none) is migrated without one.
- Spring Boot. The `org.springframework.boot` plugin at a literal version,
  with `io.spring.dependency-management` or
  `platform(SpringBootPlugin.BOM_COORDINATES)`, → `[managed]` Boot's BOM,
  `spring-boot-dependencies` at that version. The plugin compiles with
  `-parameters`, which goes into `java.javac-args`, and makes the
  `@SpringBootApplication` class the main class when none is named, which
  migration does by reading the main sources. `bootJar`'s nested layout is not
  reproduced: `jrs package --fat` builds a flat jar with Spring's registries
  merged (§9.2), and a review line says so.
- Formatters and checkers. Spotless's `googleJavaFormat(...)` and
  `ktfmt(...)` steps → `format` and `format-check` tasks at the version
  given, with `.aosp()`, `.googleStyle()` and `.kotlinlangStyle()`; its other
  steps get a review line. The `checkstyle`, `pmd` and `com.github.spotbugs`
  plugins → `checkstyle`, `pmd` and `spotbugs` tasks, at `toolVersion`, with
  Checkstyle's `configFile` (Gradle's `config/checkstyle/checkstyle.xml`
  otherwise) and PMD's `ruleSetFiles` / `ruleSets` (Gradle's
  `category/java/errorprone.xml` otherwise; a PMD 6 version is reviewed and
  PMD 7 run). The checks go into `hooks.post-compile`. The `org.cyclonedx.bom`
  and `com.github.jk1.dependency-license-report` plugins get a review line
  pointing at `jrs package --sbom` and `jrs licenses`, and the osdetector
  plugin's `osdetector.classifier` becomes `{os-classifier}` (§8.10).
- The Shadow plugin (`com.github.johnrengelman.shadow`, `com.gradleup.shadow`,
  `io.github.goooler.shadow`). `shadowJar` is `jrs package --fat`, and a review
  line says so. Its `relocate` calls with literal packages (in `shadowJar { }`,
  `tasks.shadowJar { }`, `tasks.named("shadowJar")` or
  `tasks.withType<ShadowJar>`) → `[package.relocate]` (§9.9), with a closure's
  `exclude` calls; `include`, which narrows a relocation, is reported.
- Version variables. A variable is read when it is assigned exactly once, to
  a string literal or to another variable that is, outside a conditional or a
  loop: `ext { x = '1.2' }`, `set('x', '1.2')` there, and `ext.x = '1.2'` (also
  inside `buildscript { }`), `def x = '1.2'`, the Kotlin DSL's
  `val x = "1.2"`, `extra["x"] = "1.2"` and `val x by extra("1.2")`, and
  `x=1.2` in the `gradle.properties` beside the build file (which
  `val x: String by project` and `property("x")` read). Its value is written
  wherever a coordinate uses it — `"g:a:$x"`, `"g:a:${x}"`, `${project.x}`,
  `${rootProject.ext.x}`, `${property("x")}`, `${extra["x"]}`, map notation's
  `version: x` (and the Kotlin DSL's `version = x`) — in a dependency,
  `platform(...)`, `enforcedPlatform(...)`, `mavenBom`, `constraints { }`, and
  a plugin's version: beside its id, or, for Spring Boot and Kotlin applied
  with `apply plugin:`, on the `buildscript { }` classpath. A review line
  names each variable and what took its value, since the manifest no longer
  shows those versions moving together, and an `ext { }` block is reported
  only for the variables in it nothing used.

Anything jrs cannot read confidently is skipped and reported — never guessed:

- Version catalogs (`libs.versions.toml`) are parsed when present, since they
  are declarative; `libs.foo.bar` references are resolved through them.
  Unresolvable aliases become a warning with the reference left in a comment.
- Values worked out when Gradle runs: a variable that is reassigned, set in a
  loop or a conditional, or built by concatenation, a method call or
  `System.getenv`, and a coordinate held whole in a variable. What uses one is
  left out with the variable's name — never written without its version.
- Plugins. A multi-project build's `settings.gradle` includes become a
  workspace, its `project(":x")` dependencies path dependencies and its
  version catalog the root's `[managed]`; `subprojects { }` and
  `allprojects { }` are read into each member, and what is the same in every
  member moves into the root
  ([WORKSPACES.md §8.2](specs/WORKSPACES.md#82-gradle)).
- Custom tasks, except those that say everything in literals (§7.6,
  [TASKS.md §12](specs/TASKS.md#12-open-questions) item 5): an `Exec` task becomes
  a `run` task, a `JavaExec` over `sourceSets.main.runtimeClasspath` becomes
  `java @{classpath-argfile} <main>` depending on `build`, and a task with only
  `dependsOn` becomes an aggregate. `compileJava.dependsOn`, `test.dependsOn`,
  `run.dependsOn` and `finalizedBy` on `compileJava`, `test` or `jar` become
  `[hooks]`. A task with a `doLast { }` closure, another type, an interpolated
  value or a dependency on a task left out is listed with the reason, whole:
  half a task would run and do the wrong thing.

The report opens with a plain statement that Gradle migration is approximate
and the emitted manifest must be reviewed.

### 11.4 Output

1. `jrs.toml` in the project root. Nothing is overwritten without `--force`.
2. A comment header in the generated manifest naming the source file and the
   jrs version that produced it.
3. A migration report on stdout, in three blocks:
   - **Migrated** — what landed in the manifest.
   - **Needs review** — translated but lossy (e.g. a version range clamped to
     its lower bound, a non-default layout).
   - **Not migrated** — plugins, modules and constructs skipped, each with a
     one-line reason.
4. A suggested next step: `jrs build`, then `jrs tree` to compare the resolved
   graph against `mvn dependency:tree` / `gradle dependencies`.

Migration never runs a build, never deletes files, and never writes outside the
project root. A Gradle migration resolves the migrated dependencies once,
fetching POMs into the shared cache, so that the report can name each
package where nearest-wins and Gradle's highest-wins pick different versions
(§13.6), under **Needs review**, with the `[managed]` pin that holds it. Only
the requests the nearest-wins graph walks are compared. A graph that does not
resolve gets one review line, never a failed migration.

### 11.5 Testing

- Fixture `pom.xml` and `build.gradle[.kts]` files under
  `tests/fixtures/migrate/`, each paired with the expected `jrs.toml`; the test
  asserts an exact match so translation stays reviewable in diffs.
- Round-trip check on a fixture project: migrate, then `jrs build`, and assert
  the resolved classpath matches a checked-in expectation.
- Fixtures deliberately include unsupported constructs, so the "not migrated"
  report is tested too.

### 11.6 Kotlin, Scala and Groovy

What the builds already say about the other languages (§7.7) is translated too:

| Source | Construct | Becomes |
| --- | --- | --- |
| Gradle | `kotlin("jvm") version "x"`, `id("org.jetbrains.kotlin.jvm") version "x"` | `[kotlin] version = "x"` |
| Gradle | `kotlin("reflect")`, or a versionless `org.jetbrains.kotlin:kotlin-*` dependency | that library at `[kotlin]`'s version, as the Kotlin plugin gives its libraries, ahead of any BOM |
| Gradle | `kotlin { jvmToolchain(n) }` | `java.jdk = n` |
| Gradle | `id 'groovy'` / `id 'scala'` plus the library dependency | `[groovy]` / `[scala]`, at that dependency's version |
| Maven | `kotlin-maven-plugin` at `${kotlin.version}` | `[kotlin]`; its `<jvmTarget>` → `java.source` when that is not set |
| Maven | `scala-maven-plugin`, `gmavenplus-plugin` | `[scala]` / `[groovy]` |
| both | an explicit `kotlin-stdlib` / `scala-library` / `groovy` dependency at the compiler's version | dropped from `[dependencies]`, since it is implied; reported as migrated |
| Gradle | `freeCompilerArgs`, in `kotlin { compilerOptions { } }` or a `KotlinCompile` task's `kotlinOptions { }`, every argument a literal | `kotlinc-args`; a computed one is reported |
| Maven | `kotlin-maven-plugin` `<args>`, in its configuration or an execution's | `kotlinc-args`, each argument once |
| both | compiler plugins (`allopen`, `spring`, `serialization`, `kapt`) | not migrated, each with its reason |

A version below jrs's minimum is not migrated, and the report says why.

---

## 12. Roadmap

Milestones map one-to-one onto the README capability list, ordered so each one
produces something runnable.

### M1 — Skeleton
- CLI scaffolding, `manifest.rs`, `toolchain.rs`, `jrs clean`, `jrs init`.
- `ui/` in its plain form: mode detection, phase lines, the cursor guard.
  Landing the output layer first means no later milestone has to be retrofitted
  away from ad-hoc printing; the animated renderer arrives in M5.
- No README checkbox yet; unblocks everything below.

### M2 — Compile and package
- ☑ compiling project consisting of multiple `*.java` files
- ☑ compiling project into a single `*.jar` file
- ☑ handling build flags
- ☑ running compiled project

### M3 — Dependencies
- ☑ downloading dependencies provided in the `*.toml` file
- ☑ resolving dependencies available in maven central repository
- ☑ resolving transitive dependencies

### M4 — Tests and distribution
- ☑ executing unit tests
- ☑ creating a "fat jar" with all dependencies included within it

### M5 — Performance and polish
- ☑ parallel execution to make build process faster
- ☑ animated progress output: spinners, live download bars, ASCII summary (§5.3)
- ☑ benchmark against a fixture project with ~20 transitive dependencies;
  target: resolution dominated by network, not by jrs. Re-run the benchmark with
  `--progress never` to prove the renderer costs nothing measurable.
  `cargo bench --bench resolution` serves a 22-artifact graph from a local
  repository that adds latency to every request. Two findings:
  - About 70–80% of wall time is network; jrs's own work takes around 15 ms.
  - The first run showed the renderer did cost something: every live scope
    waited out a render tick when it ended, roughly 90 ms a build. The render
    thread now parks instead of sleeping and is woken to stop. The two modes
    are now within noise of each other.

### M6 — Migration
- ☑ migrating a project from Maven (`pom.xml`)
- ☑ migrating a project from Gradle (`build.gradle`, `build.gradle.kts`)
- Deliberately last: migration is only useful once every feature it can
  translate into actually works, and it reuses `resolve/pom.rs` from M3.

### M7 — Tasks
- ☑ user-defined tasks and lifecycle hooks: `[tasks.*]`, `[hooks]`,
  `jrs task`, `jrs task --list` (T1)
- ☑ up-to-date checks, generated sources and resources, `jrs task --watch`
  and task inputs in watch mode (T2)
- ☑ tool dependencies: a `main` action and `[tasks.<name>.dependencies]`,
  Java tools from Maven Central resolved as a graph of the task's own and
  pinned in `jrs.lock`, and `jrs tree --task` (T3)
- Added after M1–M6 had landed; the design, and the argument for narrowing
  §1.2, is in [TASKS.md](specs/TASKS.md). §7.6 is the condensed contract. T3 waited
  until T1 and T2 had seen use, since it changes the lockfile's inputs.

### M8 — JVM languages
- ☑ multi-step compile units, multi-root sources, and compilers as isolated
  tool graphs pinned in `jrs.lock` (L0)
- ☑ Kotlin (L1), Groovy (L2), and Scala 2.13 and 3 (L3), each mixed with Java
  both ways, and tested on the JUnit Platform: JUnit 5, Spock, MUnit
- ☑ `jrs init --lang`, the `jrs migrate` rows, `jrs outdated` for compiler
  versions and `jrs tree --tool` (L4)
- Added after M7; the design, and the argument for narrowing §1.2, is in
  [JVM_LANGUAGES.md](specs/JVM_LANGUAGES.md), and §7.7 is the condensed contract.
  Scaladoc and Groovydoc for `jrs doc` came later (§7.4); Kotlin's Dokka is
  still out.

### M9 — Faster builds
- ☑ class-data sharing for the test JVM, opt-in with `test.share-classes`
  (F1, §10.2)
- ☑ a local build cache for compile units, `--no-build-cache` and
  `jrs cache prune` over it (F2, §7.8)
- ☑ a warm `javac` worker for the length of a `--watch` session (F3, §7.5)
- ☑ a remote build cache, read everywhere and written only where pushing is
  on, and `jrs build --verify-cache` (F4, §7.8)
- ☑ passing test runs in the build cache (F5, §7.8)
- ☑ downloads in two waves, the test jars behind the main compile (F6, §8.3)
- ☑ the AOT cache for the test JVM, opt-in as `test.share-classes = "aot"`
  (F7, §10.2); whether it, or the archive, becomes the default waits for
  the corpus measurement [TEST_JVM_BENCHMARK.md](specs/TEST_JVM_BENCHMARK.md)
  plans
- ☑ task outputs in the build cache, opt-in with `cache = true`, outputs
  outside `target/` guarded by a record, remote task entries behind
  `[build-cache] tasks` (T1–T3 of
  [TASK_OUTPUT_CACHE.md](specs/TASK_OUTPUT_CACHE.md), §7.6, §7.8)
- Added after M8; the design, and the argument for the line §1.2 now draws
  between a compiler daemon and a `--watch` worker, is in
  [FASTER_BUILDS.md](specs/FASTER_BUILDS.md).

### M10 — Workspaces
- ☑ a root `jrs.toml` with `[workspace] members`, shared `[java]`,
  `[repositories]`, `[managed]` and language tables
- ☑ path dependencies between members, in every scope; cycles named
- ☑ one lockfile for every member, mediation once over the workspace
- ☑ members built in dependency order, compile avoidance and test selection
  across the module boundary, phase lines naming their member
- ☑ every command over the workspace, `-p` and the member it is run from;
  fat jars carrying sibling members; tasks depending on another member's
- ☑ `jrs metadata` listing every member, and the IntelliJ plugin importing
  one module per member
- ☑ `jrs migrate` of a Maven aggregator and of a Gradle build with `include`
- Added after M9; the design, and the argument for narrowing §1.2, is in
  [WORKSPACES.md](specs/WORKSPACES.md).

### M11 — Closing the gaps where Gradle wins
- ☑ workspace members built at once, up to `--jobs`, with a transcript that
  reads as one at a time (§5.3.10)
- ☑ `kotlinc` started with the small-run JVM flags, and a warm `kotlinc`
  worker under `--watch` (§7.5)
- ☑ `jrs jdk list`, `jrs jdk install` and the opt-in download of a pinned JDK
  (§7.1, §8.5)
- ☑ `jrs self update --to`, `setup-jrs`'s `version: manifest`,
  `install.sh --version-from` and `jrs wrapper` (§4.3)
- ☑ `cargo bench --bench kotlinc` and the critical path through a
  workspace's members in the comparison
- The design and its gates are in
  [GRADLE_GAPS.md](specs/GRADLE_GAPS.md).
- ☑ API changes followed in rounds, and the tests and workspace members
  following the class directories they compile against class by class
  (§7.2)
- ☑ a workspace command's pool of warm `javac` workers (§7.5), and `javac`'s
  AOT cache on JDK 25 (§7.2)
- ☑ members' tests at once with `workspace.parallel-tests`
  ([WORKSPACES.md](specs/WORKSPACES.md) §6.2), and the first fork dumping
  the test JVM's archive (§10.2)
- ☑ jars that copy a dependency's deflated entries as they are, and deflate
  the rest on every core
- The plan, and the opt-in daemon it keeps for last, are in
  [BEATING_THE_DAEMON.md](specs/BEATING_THE_DAEMON.md).
- ☑ `javac`'s archive made outside an edit and by the second command that
  finds none, the worker's own AOT cache, its first JVM started with the
  command, a worker for a single-module build's later rounds (§7.2, §7.5),
  and `test.share-classes = true` as the AOT cache on JDK 25 with a
  remembered fallback to the archive (§10.2)
- ☑ the caches made where no build waits on them: `javac`'s trained beside
  the first command and by `jrs fetch` and `jrs jdk install`, one recorder
  per archive, AOT caches assembled on threads joined at the command's end,
  workers stopped at once and early, the first worker primed, and the
  rounds' worker started beside the first round (§7.2, §7.5)
- Its second step is in
  [BEATING_THE_DAEMON_2.md](specs/BEATING_THE_DAEMON_2.md), and its
  third, the caches made where no build waits on them, in
  [BEATING_THE_DAEMON_3.md](specs/BEATING_THE_DAEMON_3.md).

Tick the corresponding README boxes as each lands — the README is the
user-facing progress tracker, this document is the design behind it.

### 12.1 Where the implementation diverges

Four places where the code deliberately does something other than what is
written above. Each is a smaller deviation than the alternative would have been.

1. **The console launcher's flag is `--scan-class-path`, not
   `--select-class-path`** (§10.2). The latter is not an option the JUnit
   Platform Console Launcher has; the invocation as specified would not run.
   On launchers from 1.10 onwards the `execute` subcommand is passed too,
   since going without it is deprecated and prints a warning.
2. **The live test counter shows a running count, not `23/31`** (§5.3.5). The
   launcher does not announce a total before it starts, and a discovery pass to
   learn one would double JVM startup for a cosmetic gain. The marks bar carries
   the same information; the authoritative totals come from the launcher's own
   summary, which jrs parses and reports on the `Finished` line.
3. **The fat jar is written straight from the dependency jars, with no staging
   directory** (§9.2). The resulting archive is identical — first-wins ordering
   is preserved by reading in classpath order — and a build that packages 40 MB
   of dependencies does not write 40 MB to disk twice.
4. **Phase lines are emitted by the command layer, not by the live scopes.** The
   spec's plain mode "prints one line when a phase starts" (§5.3.1); doing that
   inside `spinner()` would have made the animated and plain transcripts
   diverge. Instead every phase line is unconditional and a live scope adds only
   motion, which is what makes the two modes provably the same build.

---

## 13. Open questions

Answered by the implementation. The questions are kept because the reasoning is
still the interesting part; the **decision** lines record what was settled on.

1. **Dependency crates.** Which to take on? Candidates: `clap` (CLI),
   `serde` + `toml` (manifest), `ureq`/`reqwest` (HTTP), `quick-xml`
   (POM), `zip` (jar), `rayon` (parallelism), `thiserror` (errors),
   `sha1`/`sha2` (checksums), `indicatif` + `console` (progress UI).
   Each one costs compile time and readability;
   the experiment's value argues for a minimal set.
   **Decision:** `clap`, `toml` (with `serde` for its derives), `ureq`,
   `quick-xml`, `zip`, `rayon`, `thiserror`, `sha1`/`sha2`, `terminal_size`,
   and `libc` on unix for the signal handler. No `indicatif`, no `console`,
   no `walkdir` — see 10. Downloading a JDK (§7.1) added none: `ureq`,
   `sha2`, `zip`, `json.rs` and the system `tar` cover it, and the `jrsw`
   scripts (§4.3) are shell.
   `jrs add`/`jrs remove` and shell completions looked as if they needed
   `toml_edit` and `clap_complete`; both are hand-rolled instead. The first is
   a line editor for the dependency tables that refuses what it cannot edit
   safely (§4.5). The second is a generator driven by clap's own introspection
   of the command definition.
2. **Async or threads?** `rayon` + blocking `ureq` keeps the code simple and
   is likely fast enough given downloads are the bottleneck; `tokio` +
   `reqwest` scales better but colours the whole codebase.
   **Decision:** threads. `rayon` with a pool sized to `--jobs`, and blocking
   `ureq`. Downloads dominate, and nothing in the codebase is `async`.
3. **JDK version floor.** `--release` requires JDK 9+. Is JDK 17 a reasonable
   minimum, given the manifest's `edition = "2024"` posture?
   **Decision:** 17. `toolchain::MINIMUM_JDK` enforces it with an actionable
   error naming the JDK it found.
4. **Should `jrs.lock` be committed?** Cargo says yes for binaries, no for
   libraries. Java has no such split — proposal: always commit.
   **Decision:** always commit. The generated file says so in its header, and
   it records no absolute paths, so it is machine-independent.
5. **Fat-jar shading.** Package relocation (Maven Shade-style) is a real need
   for dependency conflicts but a large chunk of work. Out of scope for v1?
   **Decision:** out of scope for v1, where duplicate classes were reported by
   name, with both sources, rather than relocated. Since added as
   `[package.relocate]` (§9.9), once it turned out to need no crate: a class is
   relocated by rewriting its constant pool's names in place, which leaves
   every index, and so the rest of the class file, as it was.
6. **Nearest-wins vs. highest-wins** for version conflicts. Maven does
   nearest, Gradle does highest. Nearest is specified above; highest surprises
   users less in practice. Worth revisiting once real projects exercise it.
   **Decision:** nearest-wins, as specified, with a warning naming both
   versions and the depth the winner came from. `jrs migrate` of a Gradle
   build names where the two disagree (§11.4).
7. **Test engines beyond JUnit 5.** JUnit 4 and TestNG are still common —
   pluggable engine selection, or JUnit 5 only?
   **Decision:** the JUnit Platform only. JUnit 5 came first. JUnit 4 followed
   through the Vintage engine, which the console launcher bundles, so a project
   on `junit:junit` needs nothing else. JUnit 6 runs like 5. TestNG stays out:
   it would mean a second launcher and a second output format to follow.
8. **Windows support.** Path separators (`;` vs `:`) on the classpath and
   `.exe` suffixes on toolchain binaries need handling from the start if it is
   in scope at all.
   **Decision:** in scope, and handled — `Toolchain::classpath_separator`, the
   `.exe` suffix, `%LOCALAPPDATA%` for the cache, and drive letters in
   `file://` URLs. CI runs the whole suite on Linux, macOS and Windows.
9. **Gradle migration fidelity.** Pattern extraction (§11.3) is honest but
   limited. The alternative — shelling out to `gradle dependencies` and parsing
   its output — is far more accurate, at the cost of requiring a working Gradle
   install and a slow build. Worth offering as an opt-in `--probe` flag?
   **Decision:** no `--probe`. Pattern extraction it is, and the report opens
   by saying the translation is approximate.
10. **Hand-rolled renderer or `indicatif`?** `indicatif` gives multi-bar layout,
    tick threads and terminal-width handling for free; hand-rolling it is maybe
    300 lines of ANSI escapes and is more in the spirit of a build system whose
    value is being readable end to end. The `ui/` boundary (§6.2) means this can
    be decided late and reversed.
    **Decision:** hand-rolled. `ui/render.rs` is the only module that writes an
    escape sequence, and it is about 200 lines.
11. **Should `jrs migrate` offer multi-module output?** A Maven aggregator could
    emit one `jrs.toml` per module. That is a useful escape hatch, but it edges
    towards the multi-module support §1.2 rules out.
    **Decision:** first no — `<modules>` and `include` were listed in the
    report with a suggestion to run `jrs migrate --path <module>` on each —
    and then, once workspaces narrowed §1.2, yes: a multi-module build
    migrates into a workspace ([WORKSPACES.md §8](specs/WORKSPACES.md#8-migration)).
12. **User-defined build steps.** §1.2 first ruled out "plugin systems, custom
    task graphs, or a build DSL". But real projects nearly always have a step
    of their own: sources generated before `javac`, a jar signed or checksummed
    after `jar`. A wrapper script handles chores, but cannot reach into the
    middle of `jrs build`, and cannot see the pinned JDK or the resolved
    classpath. Embedded scripting (Rhai, Lua), native or WASM plugins, and a
    Java plugin API were the other candidates; each is a DSL or a plugin system
    by another name.
    **Decision:** tasks as subprocesses (§7.6, designed in [TASKS.md](specs/TASKS.md)).
    A task is a TOML table naming a command, which is what jrs already does
    with `javac`, and it attaches only at fixed lifecycle points. There is still
    no DSL, no plugin API, and no way to rewire the built-in pipeline; build
    logic written in Java is a `script` task on the JDK's source launcher. §1.2
    was narrowed to say so. Tool dependencies (TASKS.md §8) are deferred, since
    they change the lockfile format and the resolver's inputs.
13. **Other JVM languages.** §1.2 first ruled out Kotlin, Scala and Groovy.
    But their compilers are JVM programs on Maven Central, their runtime
    libraries are ordinary dependencies, and their output is class files that
    every later phase already handles: what was missing was one compile step
    before `javac`. Compilers from `PATH`, detecting a language by extension
    with no manifest key, and delegating to Gradle, Maven or sbt were the
    alternatives.
    **Decision:** one table per language (§7.7, designed in
    [JVM_LANGUAGES.md](specs/JVM_LANGUAGES.md)). The compiler is pinned in the
    manifest and in `jrs.lock`, resolved as a graph of its own and run on the
    project's JDK, as `javac` and the JUnit launcher are. This built the
    isolated tool graph and the `[[tool]]` lockfile blocks that tool
    dependencies (12) will reuse. §1.2 was narrowed to say what stays out.
