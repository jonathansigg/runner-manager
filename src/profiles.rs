//! Server mode: runner profiles, i.e. what is installed in the runner containers before a job starts.
//!
//! A profile is a preset ("node", "rust", ...) or an entry of the settings. It becomes a Dockerfile in
//! memory and a local image `rm-profile-<id>:<hash of the recipe>`, so an unchanged recipe is never
//! built twice. Builds run one at a time in the background; the last lines stay here for the web UI.
//! The Dockerfile uses nothing that needs BuildKit: our own container has only the plain docker CLI.

use crate::autoscale::{check_image, docker, docker_time, event, kick, now, Config};
use crate::{caches, profile_import, redact, sys};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Command, Stdio};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

/// The plain base image; nothing is built for it.
pub const BASE: &str = "base";
const REPO_PREFIX: &str = "rm-profile-";
const MAX_PROFILES: usize = 30;
const MAX_SETUP: usize = 8 * 1024;
const MAX_VERIFY: usize = 2 * 1024;
const MAX_INCLUDES: usize = 10;
/// The presets as CI builds them, `<prefix><id>:<hash of the recipe>` (.github/workflows/docker.yml).
const PREBUILT: &str = "ghcr.io/jonathansigg/runner-manager-profile-";
const LOG_LINES: usize = 200;
const MAX_LINE: usize = 1000;
/// After a failed build the loop waits this long before it tries the same recipe again.
const RETRY: Duration = Duration::from_secs(600);
/// A build that takes longer hangs.
const BUILD_LIMIT: Duration = Duration::from_secs(3600);

/// A profile from the settings.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Profile {
    pub label: String,
    pub description: String,
    /// Other profiles whose content comes first, in this order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub includes: Vec<String>,
    /// The image it builds on; `None` = the global runner image.
    pub base: Option<String>,
    /// Debian/Ubuntu packages.
    pub apt: Vec<String>,
    /// Shell commands, run as root while the image is built.
    pub setup: String,
    pub env: BTreeMap<String, String>,
    /// Shell commands run at the end of the build: when they fail, the build fails.
    pub verify: String,
    /// Whether the jobs share a cargo target folder in the cache (copies of the Rust presets).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub cargo_target: bool,
    /// Where an imported profile comes from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<Source>,
}

/// The file on GitHub a profile was imported from.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Source {
    pub repo: String,
    pub path: String,
    /// Of the file as it was shown before the import.
    pub sha256: String,
    /// Changed here since the import.
    pub edited: bool,
    /// Somebody pressed "Build": before that, no waiting job may start a build of foreign commands.
    pub approved: bool,
}

pub struct Preset {
    pub id: &'static str,
    label: &'static str,
    description: &'static str,
    apt: &'static [&'static str],
    setup: &'static [&'static str],
    env: &'static [(&'static str, &'static str)],
    /// Run last: a broken image must fail the build, not the job.
    verify: &'static [&'static str],
    /// Whether the jobs share a cargo target folder in the cache.
    pub cargo_target: bool,
}

/// NodeSource's repository for Node 24: a fixed line, because `setup_lts.x` changes the major version by itself.
/// Newer Node versions come without corepack. pnpm is installed for real, not as a corepack shim: it needs
/// no download in the job and still switches to the version of the project's `packageManager` field.
/// The machine id: Nx names its cache's index after it, and without one after the host name, which every
/// container has another one of.
macro_rules! node_setup {
    ($major:literal) => {
        concat!(
            "curl -fsSL https://deb.nodesource.com/setup_",
            $major,
            ".x | bash -
DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends nodejs
command -v corepack || npm install -g corepack
rm -f /usr/bin/pnpm /usr/bin/pnpx /usr/local/bin/pnpm /usr/local/bin/pnpx
corepack enable yarn || true
npm install -g --force pnpm
[ -s /etc/machine-id ] || od -An -N16 -tx1 /dev/urandom | tr -d ' \\n' > /etc/machine-id
rm -rf /var/lib/apt/lists/* /root/.npm"
        )
    };
}
const NODE_SETUP: &str = node_setup!("24");
/// For the preset of Tauri projects, which are not all ready for 24.
const NODE22_SETUP: &str = node_setup!("22");
const NODE_VERIFY: &str = "node -v | grep '^v24[.]' && npm -v && pnpm -v";

/// Handy in Tauri projects (icon scripts, checks of shell scripts), but no reason for a build to fail on a base
/// image that does not have them. What is needed is in `apt`.
const TAURI_EXTRAS: &str = "\
export DEBIAN_FRONTEND=noninteractive
apt-get update
for p in python3-pil shellcheck; do
apt-get install -y --no-install-recommends $p || echo \"$p: not available, skipped\"
done
rm -rf /var/lib/apt/lists/*";

/// Writable for everyone: a job may add targets and toolchains, whatever user it runs as.
const RUST_SETUP: &str = "\
export RUSTUP_HOME=/opt/rustup CARGO_HOME=/opt/cargo
curl --proto '=https' --tlsv1.2 -fsSL https://sh.rustup.rs | sh -s -- -y --no-modify-path --profile minimal --default-toolchain stable --component clippy --component rustfmt
chmod -R a+rwX /opt/rustup /opt/cargo";
const RUST_VERIFY: &str = "cargo --version && rustc --version && cargo clippy --version && cargo fmt --version";
/// `cargo install` in a job puts programs into the cached CARGO_HOME (`caches::path_for` sets the runner's own).
const RUST_ENV: &[(&str, &str)] =
    &[("RUSTUP_HOME", "/opt/rustup"), ("CARGO_HOME", "/opt/cargo"), ("PATH", "/opt/cargo/bin:$PATH:/cache/cargo/bin")];

/// The official tarball of the newest version.
const GO_SETUP: &str = "\
a=$(dpkg --print-architecture)
v=$(curl -fsSL --retry 3 'https://go.dev/VERSION?m=text' | sed -n 1p)
curl -fsSL --retry 3 \"https://go.dev/dl/$v.linux-$a.tar.gz\" -o /tmp/go.tgz
rm -rf /usr/local/go
tar -xzf /tmp/go.tgz -C /usr/local --no-same-owner
rm /tmp/go.tgz";

/// Eclipse Temurin 21: old enough for the Gradle wrappers and Android plugins in use, supported until 2029.
const JDK_SETUP: &str = "\
case \"$(uname -m)\" in x86_64) a=x64 ;; *) a=aarch64 ;; esac
curl -fsSL --retry 3 \"https://api.adoptium.net/v3/binary/latest/21/ga/linux/$a/jdk/hotspot/normal/eclipse\" -o /tmp/jdk.tgz
rm -rf /opt/java
mkdir -p /opt/java
tar -xzf /tmp/jdk.tgz -C /opt/java --strip-components=1 --no-same-owner
rm /tmp/jdk.tgz";

/// Not from apt: its Maven brings a second Java, its Gradle is years old.
const MAVEN_GRADLE_SETUP: &str = "\
m=https://repo1.maven.org/maven2/org/apache/maven/apache-maven
v=$(curl -fsSL --retry 3 $m/maven-metadata.xml | grep -o '<version>3[.][0-9.]*</version>' | tr -dc '0-9.\\n' | sort -V | tail -n 1)
curl -fsSL --retry 3 \"$m/$v/apache-maven-$v-bin.tar.gz\" -o /tmp/maven.tgz
rm -rf /opt/maven /opt/gradle /opt/gradle-*
mkdir -p /opt/maven
tar -xzf /tmp/maven.tgz -C /opt/maven --strip-components=1 --no-same-owner
u=$(curl -fsSL --retry 3 https://services.gradle.org/versions/current | jq -r .downloadUrl)
curl -fsSL --retry 3 \"$u\" -o /tmp/gradle.zip
unzip -q /tmp/gradle.zip -d /opt
mv /opt/gradle-* /opt/gradle
rm /tmp/maven.tgz /tmp/gradle.zip";

/// Writable for everyone: `actions/setup-dotnet` adds versions next to this one.
const DOTNET_SETUP: &str = "\
curl -fsSL --retry 3 https://dot.net/v1/dotnet-install.sh -o /tmp/dotnet-install.sh
bash /tmp/dotnet-install.sh --channel LTS --install-dir /usr/share/dotnet
rm /tmp/dotnet-install.sh
chmod -R a+rwX /usr/share/dotnet";

/// Composer's installer, checked against the published checksum as its documentation asks for.
const COMPOSER_SETUP: &str = "\
curl -fsSL --retry 3 https://getcomposer.org/installer -o /tmp/composer-setup.php
echo \"$(curl -fsSL --retry 3 https://composer.github.io/installer.sig)  /tmp/composer-setup.php\" | sha384sum -c -
php /tmp/composer-setup.php --install-dir=/usr/local/bin --filename=composer
rm /tmp/composer-setup.php";

/// The stable branch as git clone: works on x64 and arm64, and is how Flutter updates itself.
const FLUTTER_SETUP: &str = "\
rm -rf /opt/flutter
git clone --depth 1 -b stable https://github.com/flutter/flutter.git /opt/flutter
git config --system --add safe.directory /opt/flutter
/opt/flutter/bin/flutter precache --linux --web
chmod -R a+rwX /opt/flutter";

const DOCKER_VERIFY: &str = "docker --version && docker buildx version && docker compose version";
/// The CLI only when the base image has none (packages of two sources would clash); the plugins in the
/// folder docker looks into before the ones of the distribution.
const DOCKER_SETUP: &str = "\
case \"$(uname -m)\" in x86_64) a=x86_64 b=amd64 ;; *) a=aarch64 b=arm64 ;; esac
if ! command -v docker; then
d=https://download.docker.com/linux/static/stable/$a
f=$(curl -fsSL --retry 3 $d/ | grep -o 'docker-[0-9][0-9.]*[.]tgz' | sort -uV | tail -n 1)
curl -fsSL --retry 3 \"$d/$f\" -o /tmp/docker.tgz
tar -xzf /tmp/docker.tgz -C /usr/local/bin --strip-components=1 --no-same-owner docker/docker
rm /tmp/docker.tgz
fi
p=/usr/local/lib/docker/cli-plugins
mkdir -p $p
v=$(curl -fsSLI --retry 3 -o /dev/null -w '%{url_effective}' https://github.com/docker/buildx/releases/latest)
v=${v##*/}
curl -fsSL --retry 3 \"https://github.com/docker/buildx/releases/download/$v/buildx-$v.linux-$b\" -o $p/docker-buildx
curl -fsSL --retry 3 \"https://github.com/docker/compose/releases/latest/download/docker-compose-linux-$a\" -o $p/docker-compose
chmod 755 $p/docker-buildx $p/docker-compose";

/// The browsers of the newest version; a project with another one still finds the system libraries.
const PLAYWRIGHT_SETUP: &str = "\
export PLAYWRIGHT_BROWSERS_PATH=/ms-playwright DEBIAN_FRONTEND=noninteractive
npm install -g playwright
playwright install --with-deps
chmod -R a+rwX /ms-playwright
rm -rf /var/lib/apt/lists/* /root/.npm";

/// The newest command-line tools from Google's package list. Writable for everyone: the Gradle plugin
/// adds the platforms a project needs.
const ANDROID_SETUP: &str = "\
[ \"$(uname -m)\" = x86_64 ] || { echo 'Android SDK: only x86_64' >&2; exit 1; }
export JAVA_HOME=/opt/java
s=/opt/android-sdk
r=https://dl.google.com/android/repository
f=$(curl -fsSL --retry 3 $r/repository2-3.xml | grep -o 'commandlinetools-linux-[0-9]*_latest[.]zip' | sort -uV | tail -n 1)
curl -fsSL --retry 3 \"$r/$f\" -o /tmp/tools.zip
rm -rf $s/cmdline-tools
mkdir -p $s/cmdline-tools
unzip -q /tmp/tools.zip -d $s/cmdline-tools
mv $s/cmdline-tools/cmdline-tools $s/cmdline-tools/latest
rm /tmp/tools.zip
(yes || true) | $s/cmdline-tools/latest/bin/sdkmanager --licenses > /dev/null
$s/cmdline-tools/latest/bin/sdkmanager --install platform-tools 'platforms;android-36' 'build-tools;36.0.0' > /dev/null
chmod -R a+rwX $s";

pub const PRESETS: &[Preset] = &[
    Preset {
        id: BASE,
        label: "Standard / Base",
        description: "Nur das Runner-Image, nichts zusätzlich / the plain runner image, nothing added",
        apt: &[],
        setup: &[],
        env: &[],
        verify: &[],
        cargo_target: false,
    },
    Preset {
        id: "node",
        label: "Node.js",
        description: "Node.js 24 LTS, npm, pnpm, corepack (yarn), git, build-essential",
        apt: &["ca-certificates", "curl", "gnupg", "git", "build-essential"],
        setup: &[NODE_SETUP],
        env: &[],
        verify: &[NODE_VERIFY],
        cargo_target: false,
    },
    Preset {
        id: "rust",
        label: "Rust",
        description: "Rust stable (rustup, cargo, clippy, rustfmt), pkg-config, libssl-dev, build-essential",
        apt: &["ca-certificates", "curl", "git", "build-essential", "pkg-config", "libssl-dev"],
        setup: &[RUST_SETUP],
        env: RUST_ENV,
        verify: &[RUST_VERIFY],
        cargo_target: true,
    },
    Preset {
        id: "python",
        label: "Python",
        description: "Python 3, pip, venv, build-essential",
        apt: &["ca-certificates", "curl", "git", "build-essential", "python3", "python3-dev", "python3-pip", "python3-venv"],
        setup: &[],
        // the container lives for one job: pip may write into the system
        env: &[("PIP_BREAK_SYSTEM_PACKAGES", "1")],
        verify: &["python3 --version && python3 -m pip --version && python3 -m venv --help > /dev/null"],
        cargo_target: false,
    },
    Preset {
        id: "node-rust",
        label: "Node.js + Rust",
        description: "Node.js 24 LTS, npm, pnpm und / and Rust stable (z. B. / e.g. Tauri, napi, wasm)",
        apt: &["ca-certificates", "curl", "gnupg", "git", "build-essential", "pkg-config", "libssl-dev"],
        setup: &[NODE_SETUP, RUST_SETUP],
        env: RUST_ENV,
        verify: &[NODE_VERIFY, RUST_VERIFY],
        cargo_target: true,
    },
    Preset {
        id: "tauri",
        label: "Tauri / GTK",
        description: "Rust stable, Node.js 22 LTS, npm, pnpm, WebKitGTK 4.1, GTK 3 und mehr für Tauri unter Linux / and more for Tauri on Linux",
        apt: &[
            "ca-certificates", "curl", "gnupg", "git", "build-essential", "pkg-config", "xz-utils", "python3", "libssl-dev", "libgtk-3-dev",
            "libwebkit2gtk-4.1-dev", "librsvg2-dev", "libayatana-appindicator3-dev",
        ],
        setup: &[NODE22_SETUP, RUST_SETUP, TAURI_EXTRAS],
        env: RUST_ENV,
        verify: &["rustc --version && node -v && pnpm -v && pkg-config --exists webkit2gtk-4.1 gtk+-3.0"],
        cargo_target: true,
    },
    Preset {
        id: "go",
        label: "Go",
        description: "Go (neueste Version / newest version), git, build-essential (cgo)",
        apt: &["ca-certificates", "curl", "git", "build-essential"],
        setup: &[GO_SETUP],
        env: &[("PATH", "/usr/local/go/bin:$PATH:/root/go/bin")],
        verify: &["go version && go env GOROOT"],
        cargo_target: false,
    },
    Preset {
        id: "java",
        label: "Java",
        description: "JDK 21 (Temurin), Maven 3, Gradle",
        apt: &["ca-certificates", "curl", "git", "jq", "unzip"],
        setup: &[JDK_SETUP, MAVEN_GRADLE_SETUP],
        env: &[("JAVA_HOME", "/opt/java"), ("PATH", "/opt/java/bin:/opt/maven/bin:/opt/gradle/bin:$PATH")],
        verify: &["javac -version && mvn -v && gradle --version"],
        cargo_target: false,
    },
    Preset {
        id: "dotnet",
        label: ".NET",
        description: ".NET SDK LTS (C#, F#)",
        // libicu-dev: the library's own package has the version in its name
        apt: &["ca-certificates", "curl", "git", "libicu-dev", "libssl-dev", "zlib1g-dev", "libgssapi-krb5-2"],
        setup: &[DOTNET_SETUP],
        env: &[
            ("DOTNET_ROOT", "/usr/share/dotnet"),
            ("DOTNET_INSTALL_DIR", "/usr/share/dotnet"),
            ("DOTNET_NOLOGO", "1"),
            ("DOTNET_CLI_TELEMETRY_OPTOUT", "1"),
            ("PATH", "/usr/share/dotnet:$PATH"),
        ],
        verify: &["dotnet --info"],
        cargo_target: false,
    },
    Preset {
        id: "php",
        label: "PHP",
        description: "PHP CLI mit den üblichen Erweiterungen / with the usual extensions, Composer",
        apt: &[
            "ca-certificates", "curl", "git", "unzip", "php-cli", "php-bcmath", "php-curl", "php-gd", "php-intl", "php-mbstring", "php-mysql",
            "php-pgsql", "php-sqlite3", "php-xml", "php-zip",
        ],
        setup: &[COMPOSER_SETUP],
        env: &[("COMPOSER_ALLOW_SUPERUSER", "1")],
        verify: &["php -r 'exit(extension_loaded(\"mbstring\") && extension_loaded(\"dom\") ? 0 : 1);' && php -v && composer --version"],
        cargo_target: false,
    },
    Preset {
        id: "ruby",
        label: "Ruby",
        description: "Ruby, Bundler, Compiler und Bibliotheken für native Gems / compiler and libraries for native gems",
        apt: &["ca-certificates", "curl", "git", "build-essential", "pkg-config", "ruby-full", "libffi-dev", "libgmp-dev", "libssl-dev", "libyaml-dev", "zlib1g-dev"],
        setup: &["command -v bundle || gem install bundler --no-document"],
        // keeps the downloaded gems in BUNDLE_USER_CACHE, which leads to the cache
        env: &[("BUNDLE_GLOBAL_GEM_CACHE", "true")],
        verify: &["ruby -v && gem -v && bundle -v"],
        cargo_target: false,
    },
    Preset {
        id: "flutter",
        label: "Flutter / Dart",
        description: "Flutter stable, Dart, für Web und Linux-Desktop / for web and Linux desktop (ohne / without Android SDK)",
        apt: &[
            "ca-certificates", "curl", "git", "unzip", "xz-utils", "zip", "build-essential", "clang", "cmake", "ninja-build", "pkg-config", "libgtk-3-dev",
            "libglu1-mesa", "liblzma-dev",
        ],
        setup: &[FLUTTER_SETUP],
        env: &[("PATH", "/opt/flutter/bin:$PATH")],
        verify: &["flutter --version && dart --version"],
        cargo_target: false,
    },
    Preset {
        id: "docker",
        label: "Docker",
        description: "Docker CLI, buildx, compose (braucht den Docker-Zugriff des Ziels / needs the target’s Docker access)",
        apt: &["ca-certificates", "curl", "git"],
        setup: &[DOCKER_SETUP],
        env: &[],
        verify: &[DOCKER_VERIFY],
        cargo_target: false,
    },
    Preset {
        id: "node-docker",
        label: "Node.js + Docker",
        description: "Node.js 24 LTS, npm, pnpm, Docker CLI, buildx, compose (braucht den Docker-Zugriff des Ziels / needs the target’s Docker access)",
        apt: &["ca-certificates", "curl", "gnupg", "git", "build-essential"],
        setup: &[NODE_SETUP, DOCKER_SETUP],
        env: &[],
        verify: &[NODE_VERIFY, DOCKER_VERIFY],
        cargo_target: false,
    },
    Preset {
        id: "playwright",
        label: "Playwright",
        description: "Node.js 24 LTS, npm, pnpm, Playwright mit / with Chromium, Firefox, WebKit",
        apt: &["ca-certificates", "curl", "gnupg", "git", "build-essential"],
        setup: &[NODE_SETUP, PLAYWRIGHT_SETUP],
        env: &[("PLAYWRIGHT_BROWSERS_PATH", "/ms-playwright")],
        // really starts a browser: a missing library shows here
        verify: &[NODE_VERIFY, "playwright --version && playwright screenshot --browser chromium about:blank /tmp/check.png && rm /tmp/check.png"],
        cargo_target: false,
    },
    Preset {
        id: "cpp",
        label: "C / C++",
        description: "GCC, Clang (clang-format, clang-tidy, lld), CMake, Ninja, ccache, gdb",
        apt: &[
            "ca-certificates", "curl", "git", "build-essential", "clang", "clang-format", "clang-tidy", "lld", "cmake", "ninja-build", "ccache", "gdb",
            "pkg-config", "autoconf", "automake", "libtool",
        ],
        setup: &[],
        env: &[("CMAKE_C_COMPILER_LAUNCHER", "ccache"), ("CMAKE_CXX_COMPILER_LAUNCHER", "ccache")],
        verify: &["g++ --version && cmake --version && ninja --version && ccache --version && echo 'int main() {}' | clang++ -x c++ - -o /tmp/check && /tmp/check && rm /tmp/check"],
        cargo_target: false,
    },
    Preset {
        id: "android",
        label: "Android",
        description: "Android SDK (cmdline-tools, platform-tools, Platform 36, Build-Tools 36), JDK 21; nur / only x86_64",
        apt: &["ca-certificates", "curl", "git", "unzip"],
        setup: &[JDK_SETUP, ANDROID_SETUP],
        env: &[
            ("JAVA_HOME", "/opt/java"),
            ("ANDROID_HOME", "/opt/android-sdk"),
            ("ANDROID_SDK_ROOT", "/opt/android-sdk"),
            ("PATH", "/opt/java/bin:/opt/android-sdk/cmdline-tools/latest/bin:/opt/android-sdk/platform-tools:$PATH"),
        ],
        verify: &["javac -version && sdkmanager --version && adb --version"],
        cargo_target: false,
    },
];

pub fn preset(id: &str) -> Option<&'static Preset> {
    PRESETS.iter().find(|p| p.id == id)
}

impl Preset {
    /// To copy and change. Without the variables the cache sets anyway: in a profile they would win over it.
    fn as_profile(&self) -> Profile {
        let cached = caches::env(false, 1);
        Profile {
            label: self.label.into(),
            description: self.description.into(),
            apt: self.apt.iter().map(|s| s.to_string()).collect(),
            setup: self.setup.join("\n"),
            env: self.env.iter().filter(|(k, _)| cached.iter().all(|(c, _)| c != k)).map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            verify: self.verify.join("\n"),
            cargo_target: self.cargo_target,
            ..Default::default()
        }
    }
}

// ---- validation --------------------------------------------------------------------------

/// Part of an image name, so lower case and no dash at the ends.
fn valid_id(id: &str) -> bool {
    (1..=40).contains(&id.len())
        && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !id.starts_with('-')
        && !id.ends_with('-')
}

/// No option ("-o...") and no removal ("name-").
fn valid_package(p: &str) -> bool {
    (1..=100).contains(&p.len())
        && p.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && !p.ends_with('-')
        && p.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || ".+-:".contains(c))
}

fn valid_env_name(n: &str) -> bool {
    n.len() <= 100
        && n.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

impl Profile {
    pub fn validate(&self) -> Result<(), String> {
        if self.label.chars().count() > 80 || self.label.contains(char::is_control) {
            return Err("Ungültiger Name / invalid label".into());
        }
        if self.description.chars().count() > 500 || self.description.contains(char::is_control) {
            return Err("Beschreibung / description: max. 500".into());
        }
        if let Some(s) = &self.source {
            s.validate()?;
        }
        self.base.as_deref().map_or(Ok(()), check_image)?;
        if self.includes.len() > MAX_INCLUDES {
            return Err(format!("includes: max. {MAX_INCLUDES}"));
        }
        if self.apt.len() > 200 {
            return Err("apt: max. 200".into());
        }
        if let Some(p) = self.apt.iter().find(|p| !valid_package(p)) {
            return Err(format!("Ungültiges Paket / invalid package: {p:?}"));
        }
        if self.setup.len() > MAX_SETUP || self.setup.contains('\0') {
            return Err("setup: max. 8 KB".into());
        }
        if self.verify.len() > MAX_VERIFY || self.verify.contains('\0') {
            return Err("verify: max. 2 KB".into());
        }
        if self.env.len() > 100 {
            return Err("env: max. 100".into());
        }
        for (k, v) in &self.env {
            if !valid_env_name(k) {
                return Err(format!("Ungültiger Variablenname / invalid variable name: {k:?}"));
            }
            if v.len() > 4096 || v.contains(char::is_control) {
                return Err(format!("Ungültiger Wert / invalid value: {k}"));
            }
            if k == "PATH" && !v.contains("$PATH") && !v.contains("${PATH}") {
                return Err("PATH: muss $PATH enthalten / must contain $PATH".into());
            }
        }
        Ok(())
    }

    /// Imported, and nobody pressed "Build" yet.
    pub fn awaits_approval(&self) -> bool {
        self.source.as_ref().is_some_and(|s| !s.approved)
    }
}

impl Source {
    fn validate(&self) -> Result<(), String> {
        profile_import::check_place(&self.repo, &self.path)?;
        if self.sha256.len() != 64 || !self.sha256.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err("source: sha256".into());
        }
        Ok(())
    }
}

/// An id like this one that no preset and no profile has.
pub fn free_id(profiles: &BTreeMap<String, Profile>, id: &str) -> String {
    let taken = |i: &str| preset(i).is_some() || profiles.contains_key(i);
    if valid_id(id) && !taken(id) {
        return id.into();
    }
    let stem: String = id.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let words: Vec<&str> = stem.split('-').filter(|w| !w.is_empty()).collect();
    let stem: String = words.join("-").chars().take(36).collect();
    let stem = if stem.is_empty() { "profile" } else { stem.trim_end_matches('-') };
    let numbered = (2..).map(|n| format!("{stem}-{n}"));
    std::iter::once(stem.to_string()).chain(numbered).find(|i| !taken(i)).unwrap_or_default()
}

pub fn validate(profiles: &BTreeMap<String, Profile>) -> Result<(), String> {
    if profiles.len() > MAX_PROFILES {
        return Err(format!("profiles: max. {MAX_PROFILES}"));
    }
    for (id, p) in profiles {
        if !valid_id(id) || preset(id).is_some() {
            return Err(format!("Ungültige oder vergebene Profil-ID / invalid or taken profile id: {id:?}"));
        }
        p.validate().map_err(|e| format!("{id}: {e}"))?;
        parts(profiles, id).map_err(|e| format!("{id}: {e}"))?;
    }
    Ok(())
}

// ---- profiles made of others -------------------------------------------------------------

/// What contributes to an image: a preset or an own profile, without what that one includes.
enum Part<'a> {
    Preset(&'static Preset),
    Own(&'a str, &'a Profile),
}

/// The profile and everything it includes, in the order of building: the included ones first, each once.
fn parts<'a>(profiles: &'a BTreeMap<String, Profile>, id: &'a str) -> Result<Vec<Part<'a>>, String> {
    fn add<'a>(profiles: &'a BTreeMap<String, Profile>, id: &'a str, open: &mut Vec<&'a str>, seen: &mut HashSet<&'a str>, out: &mut Vec<Part<'a>>) -> Result<(), String> {
        if open.contains(&id) {
            return Err(format!("Profile enthalten sich gegenseitig / profiles include each other: {} → {id}", open.join(" → ")));
        }
        if !seen.insert(id) {
            return Ok(());
        }
        if let Some(p) = preset(id) {
            if id == BASE && !open.is_empty() {
                return Err("base enthält nichts / base holds nothing to include".into());
            }
            out.push(Part::Preset(p));
            return Ok(());
        }
        let (id, p) = profiles.get_key_value(id).ok_or_else(|| format!("unbekanntes Profil / unknown profile: {id:?}"))?;
        open.push(id);
        for i in &p.includes {
            add(profiles, i, open, seen, out)?;
        }
        open.pop();
        out.push(Part::Own(id, p));
        Ok(())
    }
    let mut out = Vec::new();
    add(profiles, id, &mut Vec::new(), &mut HashSet::new(), &mut out)?;
    Ok(out)
}

/// The profile itself or one it includes that was imported, and nobody pressed "Build" there yet.
pub fn unapproved<'a>(profiles: &'a BTreeMap<String, Profile>, id: &'a str) -> Option<&'a str> {
    let all = parts(profiles, id).unwrap_or_default();
    all.into_iter().find_map(|p| if let Part::Own(id, p) = p { p.awaits_approval().then_some(id) } else { None })
}

/// Whether its jobs share a cargo target folder in the cache.
pub fn cargo_target(profiles: &BTreeMap<String, Profile>, id: &str) -> bool {
    parts(profiles, id).unwrap_or_default().iter().any(|p| match p {
        Part::Preset(p) => p.cargo_target,
        Part::Own(_, p) => p.cargo_target,
    })
}

/// Whether an own profile among the parts sets this variable: it wins over the one of the cache.
pub fn sets(profiles: &BTreeMap<String, Profile>, id: &str, name: &str) -> bool {
    parts(profiles, id).unwrap_or_default().iter().any(|p| matches!(p, Part::Own(_, p) if p.env.contains_key(name)))
}

// ---- the Dockerfile ----------------------------------------------------------------------

/// Everything that decides what an image contains.
#[derive(Debug, Clone, PartialEq)]
pub struct Recipe {
    pub id: String,
    base: String,
    apt: Vec<String>,
    steps: Vec<Step>,
    verify: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
enum Step {
    Run(String),
    /// Also for the steps after it: the commands of a profile find the tools of those it includes.
    Env(String, String),
}

/// One RUN step. The JSON form keeps a script of several lines on one line, and nothing in it can end
/// the step or start another one.
fn run_step(script: &str) -> String {
    format!("RUN {}\n", json!(["/bin/bash", "-exo", "pipefail", "-c", script]))
}

/// One ENV line; `$` is a plain character, except for `$PATH` in PATH.
fn env_line(name: &str, value: &str) -> String {
    let mut v = value.replace('\\', "\\\\").replace('"', "\\\"").replace('$', "\\$");
    if name == "PATH" {
        v = v.replace("\\${PATH}", "\\$PATH").replace("\\$PATH", "${PATH}");
    }
    format!("ENV {name}=\"{v}\"\n")
}

impl Recipe {
    /// The recipe of a profile; `None` for "base" and unknown ids. `image` is a target's own image and
    /// wins over the profile's base, `global` is the default.
    pub fn new(profiles: &BTreeMap<String, Profile>, id: &str, image: Option<&str>, global: &str) -> Option<Recipe> {
        if id == BASE {
            return None;
        }
        let parts = parts(profiles, id).ok()?;
        // its own base, else the one of the first it includes
        let own = profiles.get(id).and_then(|p| p.base.as_deref());
        let included = parts.iter().find_map(|p| if let Part::Own(_, p) = p { p.base.as_deref() } else { None });
        let mut r = Recipe {
            id: id.into(),
            base: image.or(own).or(included).unwrap_or(global).into(),
            apt: Vec::new(),
            steps: Vec::new(),
            verify: Vec::new(),
        };
        let single = parts.len() == 1;
        for p in &parts {
            match p {
                Part::Preset(p) => {
                    r.add(single, p.apt.iter().copied(), p.setup.iter().copied(), p.env.iter().copied(), p.verify.iter().copied());
                }
                Part::Own(_, p) => {
                    let env = p.env.iter().map(|(k, v)| (k.as_str(), v.as_str()));
                    r.add(single, p.apt.iter().map(String::as_str), [p.setup.as_str()].into_iter(), env, [p.verify.as_str()].into_iter());
                }
            }
        }
        Some(r)
    }

    /// The next part. `single`: there is no other one, its packages stay as they are written. What an
    /// earlier part did already is not done twice.
    fn add<'a>(
        &mut self,
        single: bool,
        apt: impl Iterator<Item = &'a str>,
        setup: impl Iterator<Item = &'a str>,
        env: impl Iterator<Item = (&'a str, &'a str)>,
        verify: impl Iterator<Item = &'a str>,
    ) {
        for a in apt {
            if single || !self.apt.iter().any(|o| o == a) {
                self.apt.push(a.into());
            }
        }
        for s in setup.filter(|s| !s.trim().is_empty()) {
            let step = Step::Run(s.replace("\r\n", "\n"));
            if !self.steps.contains(&step) {
                self.steps.push(step);
            }
        }
        for (k, v) in env {
            // PATH grows with every part; of any other variable the last value counts
            let mut same = self.steps.iter().rev().filter_map(|s| if let Step::Env(n, o) = s { (n == k).then_some(o) } else { None });
            let known = if k == "PATH" { same.any(|o| o == v) } else { same.next().is_some_and(|o| o == v) };
            if !known {
                self.steps.push(Step::Env(k.into(), v.into()));
            }
        }
        for s in verify.filter(|s| !s.trim().is_empty()) {
            let s = s.replace("\r\n", "\n");
            if !self.verify.contains(&s) {
                self.verify.push(s);
            }
        }
    }

    /// `user` is the one the base image runs as; the build itself needs root.
    fn dockerfile(&self, user: &str) -> String {
        let mut d = format!("FROM {}\nUSER root\n", self.base);
        if !self.apt.is_empty() {
            d += &run_step(&format!(
                "export DEBIAN_FRONTEND=noninteractive\napt-get update\napt-get install -y --no-install-recommends {}\nrm -rf /var/lib/apt/lists/*",
                self.apt.join(" ")
            ));
        }
        for s in &self.steps {
            d += &match s {
                Step::Run(s) => run_step(s),
                Step::Env(k, v) => env_line(k, v),
            };
        }
        self.verify.iter().for_each(|s| d += &run_step(s));
        if !user.is_empty() {
            d += &format!("USER {user}\n");
        }
        d
    }

    /// The local image; its tag changes with the recipe.
    pub fn image(&self) -> String {
        let hash = Sha256::digest(self.dockerfile("?"));
        let hex: String = hash.iter().take(6).map(|b| format!("{b:02x}")).collect();
        format!("{REPO_PREFIX}{}:{hex}", self.id)
    }

    /// The image CI has built from exactly this recipe. Only for the presets on the usual runner image.
    fn prebuilt(&self) -> Option<String> {
        let usual = preset(&self.id).is_some() && self.base == Config::default().image;
        (usual && cfg!(target_arch = "x86_64")).then(|| self.image().replacen(REPO_PREFIX, PREBUILT, 1))
    }
}

/// For CI (`--print-dockerfile <preset> [user of the base image]`): the image's name as a comment, then
/// the Dockerfile the manager would build.
pub fn print_dockerfile(id: &str, user: &str) -> Option<String> {
    let r = Recipe::new(&BTreeMap::new(), id, None, &Config::default().image)?;
    Some(format!("# {}\n{}", r.image(), r.dockerfile(user)))
}

/// For CI (`--print-presets`): the presets that are built, as a JSON list.
pub fn print_presets() -> String {
    json!(PRESETS.iter().map(|p| p.id).filter(|id| *id != BASE).collect::<Vec<_>>()).to_string()
}

/// What a profile holds and the Dockerfile made from it, for the web UI. The base image's user is not known
/// here, so the last line may be missing.
pub fn detail(cfg: &Config, id: &str) -> Option<Value> {
    let p = preset(id).map(Preset::as_profile).or_else(|| cfg.profiles.get(id).cloned())?;
    let dockerfile = cfg.recipes_of(id).first().map_or_else(|| format!("FROM {}\n", cfg.image), |r| r.dockerfile(""));
    Some(json!({ "id": id, "profile": p, "dockerfile": dockerfile }))
}

/// The Dockerfile of a profile that is not in the settings yet.
pub fn draft_dockerfile(p: &Profile, image: &str) -> String {
    let all = [("draft".to_string(), p.clone())].into();
    Recipe::new(&all, "draft", None, image).map(|r| r.dockerfile("")).unwrap_or_default()
}

// ---- builds ------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum BuildState {
    Done,
    Failed,
    /// Running or in the queue.
    Building,
}

struct Build {
    state: BuildState,
    log: VecDeque<String>,
    error: String,
    ended: Instant,
}

#[derive(Default)]
struct Builds {
    /// The images docker has, and when they were created. `None` = not read yet, or docker failed.
    local: Option<BTreeMap<String, Option<u64>>>,
    /// By image.
    builds: BTreeMap<String, Build>,
    queue: VecDeque<(Recipe, bool)>,
    working: bool,
}

impl Builds {
    fn usable(&self, image: &str) -> bool {
        self.local.as_ref().is_some_and(|l| l.contains_key(image))
    }

    /// Whether to put this image into the queue now.
    fn wanted(&self, image: &str, force: bool, now: Instant) -> bool {
        match self.builds.get(image) {
            Some(b) if b.state == BuildState::Building => false,
            _ if force => true,
            Some(b) if b.state == BuildState::Failed && now.duration_since(b.ended) < RETRY => false,
            // without a list from docker nobody knows whether it is needed
            _ => self.local.is_some() && !self.usable(image),
        }
    }
}

fn state() -> MutexGuard<'static, Builds> {
    static S: OnceLock<Mutex<Builds>> = OnceLock::new();
    S.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// Our images as docker lists them: `repository:tag|created`.
fn parse_images(out: &str) -> BTreeMap<String, Option<u64>> {
    out.lines()
        .filter_map(|l| l.split_once('|'))
        .filter(|(n, _)| n.starts_with(REPO_PREFIX) && !n.ends_with(":<none>"))
        .map(|(n, t)| (n.to_string(), docker_time(t)))
        .collect()
}

fn list_images() -> Result<BTreeMap<String, Option<u64>>, String> {
    let mut c = docker();
    c.args(["image", "ls", "--filter", &format!("reference={REPO_PREFIX}*"), "--format", "{{.Repository}}:{{.Tag}}|{{.CreatedAt}}"]);
    let o = sys::run(c, None)?;
    if o.ok {
        Ok(parse_images(&o.stdout))
    } else {
        Err(o.text())
    }
}

/// Reads which images are there; once per look of the loop.
pub fn refresh() -> Result<(), String> {
    let (local, r) = match list_images() {
        Ok(l) => (Some(l), Ok(())),
        Err(e) => (None, Err(e)),
    };
    state().local = local;
    r
}

/// Whether runners can start with this image.
pub fn usable(image: &str) -> bool {
    state().usable(image)
}

/// Why this image cannot be used: its last build failed.
pub fn failure(image: &str) -> Option<String> {
    let s = state();
    let failed = s.builds.get(image).filter(|b| b.state == BuildState::Failed && !s.usable(image));
    failed.map(|b| b.error.clone())
}

/// Starts a build in the background unless the image is there, on its way, or failed a moment ago.
/// `force` builds in any case, from the newest base image.
pub fn request(r: &Recipe, force: bool) {
    let image = r.image();
    let mut s = state();
    if !s.wanted(&image, force, Instant::now()) {
        return;
    }
    s.builds.insert(image, Build { state: BuildState::Building, log: VecDeque::new(), error: String::new(), ended: Instant::now() });
    s.queue.push_back((r.clone(), force));
    if !std::mem::replace(&mut s.working, true) {
        std::thread::spawn(work);
    }
}

/// The web UI's button. Err = there is nothing to build.
pub fn rebuild(cfg: &Config, id: &str) -> Result<(), String> {
    if id == BASE {
        return Err("Das Profil base wird nicht gebaut / the profile base needs no build".into());
    }
    let recipes = cfg.recipes_of(id);
    if recipes.is_empty() {
        return Err(format!("Unbekanntes Profil / unknown profile: {id}"));
    }
    if let Some(i) = unapproved(&cfg.profiles, id) {
        return Err(format!("Enthält das importierte Profil {i}: erst dort „Jetzt bauen“ drücken / includes the imported profile {i}: press “Build now” there first"));
    }
    recipes.iter().for_each(|r| request(r, true));
    Ok(())
}

/// Builds one after the other until the queue is empty.
fn work() {
    loop {
        let (r, force) = {
            let mut s = state();
            match s.queue.pop_front() {
                Some(j) => j,
                None => {
                    s.working = false;
                    return;
                }
            }
        };
        let (id, image, t) = (&r.id, r.image(), Instant::now());
        event("info", format!("Profil {id} wird gebaut / building profile {id}"));
        let result = build(&r, &image, force);
        {
            let mut s = state();
            if result.is_ok() {
                s.local.get_or_insert_default().insert(image.clone(), Some(now()));
            }
            if let Some(b) = s.builds.get_mut(&image) {
                b.state = if result.is_ok() { BuildState::Done } else { BuildState::Failed };
                b.error = result.clone().err().unwrap_or_default();
                b.ended = Instant::now();
            }
        }
        match result {
            Ok(()) => {
                event("info", format!("Profil {id} ist fertig ({} s) / profile {id} is ready", t.elapsed().as_secs()));
                remove_old(id);
            }
            Err(e) => event("error", format!("Profil {id}: Build fehlgeschlagen / build failed: {e}")),
        }
        kick();
    }
}

/// The user the base image runs as, "" = not set (root).
pub(crate) fn image_user(image: &str) -> Result<String, String> {
    let mut c = docker();
    c.args(["image", "inspect", "--format", "{{.Config.User}}", image]);
    let o = sys::run(c, None)?;
    if !o.ok {
        return Err(o.text());
    }
    let user = o.stdout.trim().replace("<no value>", "");
    if !user.chars().all(|c| c.is_ascii_alphanumeric() || "_.:-".contains(c)) {
        return Err(format!("{image}: user {user:?}"));
    }
    Ok(user)
}

fn image_id(image: &str) -> Option<String> {
    let mut c = docker();
    c.args(["image", "inspect", "--format", "{{.Id}}", image]);
    sys::run(c, None).ok().filter(|o| o.ok).map(|o| o.stdout.trim().to_string()).filter(|i| !i.is_empty())
}

/// Takes the ready image of CI instead of building one, if there is one.
fn fetch(remote: &str, image: &str) -> Result<(), String> {
    let mut c = docker();
    c.args(["pull", remote]);
    run_logged(c, "", image)?;
    let mut c = docker();
    c.args(["tag", remote, image]);
    let o = sys::run(c, None)?;
    // only the second name; the image stays under ours
    remove_image(remote);
    if o.ok {
        Ok(())
    } else {
        Err(o.text())
    }
}

fn build(r: &Recipe, image: &str, force: bool) -> Result<(), String> {
    if let Some(remote) = r.prebuilt().filter(|_| !force) {
        if fetch(&remote, image).is_ok() {
            return Ok(());
        }
        log_line(image, "Kein fertiges Image, es wird hier gebaut / no ready image, building it here");
    }
    let pull = || {
        let mut c = docker();
        c.args(["pull", &r.base]);
        run_logged(c, "", image)
    };
    // a base image that exists only here cannot be pulled, that is fine
    let pulled = if force { pull() } else { Ok(()) };
    let user = image_user(&r.base).or_else(|_| {
        pulled.and_then(|_| if force { Ok(()) } else { pull() })?;
        image_user(&r.base)
    })?;
    let old = if force { image_id(image) } else { None };
    let mut c = docker();
    c.args(["build", "-t", image]);
    if force {
        c.arg("--no-cache");
    }
    c.arg("-");
    run_logged(c, &r.dockerfile(&user), image)?;
    if let Some(old) = old.filter(|o| image_id(image).as_ref() != Some(o)) {
        remove_image(&old);
    }
    Ok(())
}

/// Without force: an image a container still uses stays.
fn remove_image(image: &str) {
    let mut c = docker();
    c.args(["image", "rm", image]);
    let _ = sys::run(c, None);
}

/// Removes the images of a profile's earlier recipes. Targets with their own base image have their own
/// variant of the profile: those stay.
fn remove_old(id: &str) {
    let keep: Vec<String> = crate::autoscale::config().recipes_of(id).iter().map(Recipe::image).collect();
    let prefix = format!("{REPO_PREFIX}{id}:");
    // the profile was deleted or changed while it was built: nothing is certain
    if let (false, Ok(all)) = (keep.is_empty(), list_images()) {
        all.keys().filter(|i| i.starts_with(&prefix) && !keep.contains(i)).for_each(|i| remove_image(i));
    }
}

fn log_line(image: &str, line: &str) {
    let clean = redact::clean(line, &[]);
    let mut s = state();
    let Some(b) = s.builds.get_mut(image) else { return };
    for l in clean.lines() {
        b.log.push_back(l.chars().take(MAX_LINE).collect());
        if b.log.len() > LOG_LINES {
            b.log.pop_front();
        }
    }
}

/// Copies output lines into the build log; `last` keeps the last non-empty line of this stream.
fn copy_lines(from: impl Read, image: &str, last: Option<std::sync::Arc<Mutex<String>>>) {
    let mut r = BufReader::new(from);
    let mut line = Vec::new();
    while r.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
        let text = sys::decode(&line);
        if let (Some(l), false) = (&last, text.trim().is_empty()) {
            *l.lock().unwrap_or_else(|e| e.into_inner()) = text.trim().to_string();
        }
        log_line(image, &text);
        line.clear();
    }
}

/// Runs a docker command and keeps its output in the build's log. Err = the last line of it.
fn run_logged(mut c: Command, stdin: &str, image: &str) -> Result<(), String> {
    c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = c.spawn().map_err(|e| format!("docker: {e}"))?;
    let (input, out, err) = (child.stdin.take(), child.stdout.take(), child.stderr.take());
    // the error is the last line of stderr: the two streams are read by separate threads, so the
    // last line of the merged log is not reliable
    let last_err = std::sync::Arc::new(Mutex::new(String::new()));
    let readers = [
        out.map(|o| (image.to_string(), Box::new(o) as Box<dyn Read + Send>, None)),
        err.map(|e| (image.to_string(), Box::new(e) as Box<dyn Read + Send>, Some(last_err.clone()))),
    ]
    .map(|r| r.map(|(i, r, l)| std::thread::spawn(move || copy_lines(r, &i, l))));
    if let Some(mut i) = input {
        let _ = i.write_all(stdin.as_bytes());
    }
    let start = Instant::now();
    let status = loop {
        match child.try_wait().map_err(|e| format!("docker: {e}"))? {
            Some(s) => break s,
            None if start.elapsed() > BUILD_LIMIT => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("nach {} min abgebrochen / timed out", BUILD_LIMIT.as_secs() / 60));
            }
            None => std::thread::sleep(Duration::from_millis(100)),
        }
    };
    readers.into_iter().flatten().for_each(|t| drop(t.join()));
    if status.success() {
        return Ok(());
    }
    let err_line = last_err.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let s = state();
    let last = if err_line.is_empty() { s.builds.get(image).and_then(|b| b.log.iter().rev().find(|l| !l.trim().is_empty()).cloned()) } else { Some(err_line) };
    Err(last.map_or_else(|| format!("docker: exit code {}", status.code().unwrap_or(-1)), |l| shorten(l.trim())))
}

/// The two ends of a long line: docker puts the exit code after the whole command.
fn shorten(l: &str) -> String {
    let c: Vec<char> = l.chars().collect();
    if c.len() <= 300 {
        return l.into();
    }
    format!("{} … {}", c[..140].iter().collect::<String>(), c[c.len() - 140..].iter().collect::<String>())
}

/// For the web UI: the presets, and the state of every profile.
pub fn snapshot(cfg: &Config) -> Value {
    let presets: Vec<Value> = PRESETS.iter().map(|p| json!({ "id": p.id, "label": p.label, "description": p.description })).collect();
    let mut status = serde_json::Map::new();
    status.insert(BASE.into(), json!({ "state": "ready", "image": cfg.image, "built_at": null, "log": "", "error": "" }));
    let s = state();
    for id in PRESETS.iter().map(|p| p.id).filter(|id| *id != BASE).chain(cfg.profiles.keys().map(String::as_str)) {
        // several images when targets have their own base: the one that needs attention counts
        let rank = |image: &String| match s.builds.get(image).map(|b| b.state) {
            Some(b) if b != BuildState::Done => (2, b),
            _ => (if s.usable(image) { 0 } else { 1 }, BuildState::Done),
        };
        let Some(image) = cfg.recipes_of(id).iter().map(Recipe::image).max_by_key(rank) else { continue };
        let b = s.builds.get(&image);
        let state = match rank(&image) {
            (_, BuildState::Building) => "building",
            (_, BuildState::Failed) => "error",
            (0, _) => "ready",
            _ => "none",
        };
        status.insert(
            id.into(),
            json!({
                "state": state,
                "image": image,
                "built_at": s.local.as_ref().and_then(|l| l.get(&image).copied().flatten()),
                "log": b.map(|b| b.log.iter().map(String::as_str).collect::<Vec<_>>().join("\n")).unwrap_or_default(),
                "error": b.map(|b| b.error.as_str()).unwrap_or(""),
            }),
        );
    }
    json!({ "presets": presets, "status": status })
}

#[cfg(test)]
mod tests {
    use super::*;

    const GLOBAL: &str = "me/runner:1";

    fn custom(p: Profile) -> Recipe {
        Recipe::new(&[("mine".to_string(), p)].into(), "mine", None, GLOBAL).unwrap()
    }

    fn of_preset(id: &str) -> Recipe {
        Recipe::new(&BTreeMap::new(), id, None, GLOBAL).unwrap()
    }

    #[test]
    fn a_custom_profile_becomes_a_dockerfile() {
        let p = Profile {
            apt: vec!["libfoo-dev".into(), "g++".into()],
            setup: "echo \"hi\"\r\nUSER nobody\nFROM x \\\n".into(),
            env: [("A".to_string(), "b c".to_string()), ("PATH".to_string(), "/opt/x:$PATH".to_string())].into(),
            ..Default::default()
        };
        assert_eq!(
            custom(p.clone()).dockerfile("runner:123"),
            "FROM me/runner:1\nUSER root\n\
             RUN [\"/bin/bash\",\"-exo\",\"pipefail\",\"-c\",\"export DEBIAN_FRONTEND=noninteractive\\napt-get update\\napt-get install -y --no-install-recommends libfoo-dev g++\\nrm -rf /var/lib/apt/lists/*\"]\n\
             RUN [\"/bin/bash\",\"-exo\",\"pipefail\",\"-c\",\"echo \\\"hi\\\"\\nUSER nobody\\nFROM x \\\\\\n\"]\n\
             ENV A=\"b c\"\nENV PATH=\"/opt/x:${PATH}\"\nUSER runner:123\n"
        );
        // no user in the base image: root stays; empty parts leave no step
        assert_eq!(custom(Profile { setup: " \n".into(), ..Default::default() }).dockerfile(""), "FROM me/runner:1\nUSER root\n");
        // whose image it builds on: the target's, the profile's, the global one
        let base = |own, image| {
            let p = Profile { base: own, ..p.clone() };
            Recipe::new(&[("mine".to_string(), p)].into(), "mine", image, GLOBAL).unwrap().base
        };
        assert_eq!((base(None, None), base(Some("p:1".into()), None), base(Some("p:1".into()), Some("t:1"))), (GLOBAL.into(), "p:1".into(), "t:1".into()));
        assert_eq!(Recipe::new(&BTreeMap::new(), "node", Some("t:1"), GLOBAL).unwrap().base, "t:1");
        assert_eq!(Recipe::new(&BTreeMap::new(), BASE, None, GLOBAL), None);
        assert_eq!(Recipe::new(&BTreeMap::new(), "gone", None, GLOBAL), None);
    }

    #[test]
    fn a_profile_can_be_made_of_others() {
        let own = |includes: &[&str], apt: &str, setup: &str, env: &[(&str, &str)]| Profile {
            includes: includes.iter().map(|s| s.to_string()).collect(),
            apt: vec![apt.into()],
            setup: setup.into(),
            env: env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            verify: format!("check {apt}"),
            ..Default::default()
        };
        let mut all: BTreeMap<String, Profile> = [
            ("one".to_string(), Profile { base: Some("one:1".into()), ..own(&[], "jq", "first", &[("A", "1"), ("PATH", "/one:$PATH")]) }),
            ("two".to_string(), own(&["one"], "git", "second", &[("A", "2")])),
            ("top".to_string(), own(&["two", "one", "go"], "jq", "last", &[("A", "2"), ("PATH", "$PATH:/top")])),
        ]
        .into();
        assert_eq!(validate(&all), Ok(()));
        let r = |all: &BTreeMap<String, Profile>, id: &str| Recipe::new(all, id, None, GLOBAL).unwrap();
        let top = r(&all, "top");
        // each once, the included ones first; its base comes from the first that has one
        assert_eq!((top.base.as_str(), top.apt.join(" ").as_str()), ("one:1", "jq git ca-certificates curl build-essential"));
        let steps: Vec<String> = top.steps.iter().map(|s| match s {
            Step::Run(s) => s.lines().last().unwrap().into(),
            Step::Env(k, v) => format!("{k}={v}"),
        }).collect();
        assert_eq!(steps, ["first", "A=1", "PATH=/one:$PATH", "second", "A=2", "rm /tmp/go.tgz", "PATH=/usr/local/go/bin:$PATH:/root/go/bin", "last", "PATH=$PATH:/top"]);
        assert_eq!(top.verify, ["check jq", "check git", "go version && go env GOROOT"]);

        // presets that share a step: Node is installed once
        all.insert("web".into(), Profile { includes: vec!["node".into(), "playwright".into(), "rust".into()], ..Default::default() });
        let web = r(&all, "web").dockerfile("");
        assert_eq!((web.matches("deb.nodesource.com").count(), web.matches("apt-get update").count(), web.matches("rustup.rs").count()), (1, 1, 1));
        assert!(cargo_target(&all, "web") && !cargo_target(&all, "top"));
        // the same content as the preset of both
        all.insert("both".into(), Profile { includes: vec!["node".into(), "rust".into()], ..Default::default() });
        let runs = |r: &Recipe| r.dockerfile("").lines().filter(|l| l.starts_with("RUN")).skip(1).map(String::from).collect::<Vec<_>>();
        assert_eq!(runs(&r(&all, "both")), runs(&of_preset("node-rust")));

        // a change of an included one is a new image
        let old = r(&all, "top").image();
        all.get_mut("one").unwrap().setup = "changed".into();
        assert_ne!(r(&all, "top").image(), old);
        // imported and not approved: also what includes it
        all.get_mut("one").unwrap().source = Some(Source::default());
        assert_eq!((unapproved(&all, "top"), unapproved(&all, "web"), unapproved(&all, "one")), (Some("one"), None, Some("one")));
        assert!(sets(&all, "top", "A") && !sets(&all, "both", "CARGO_HOME"));

        let bad = |id: &str, includes: &[&str]| {
            let mut all: BTreeMap<String, Profile> = [("a".to_string(), Profile { includes: vec!["b".into()], ..Default::default() }), ("b".to_string(), Profile::default())].into();
            all.insert(id.into(), Profile { includes: includes.iter().map(|s| s.to_string()).collect(), ..Default::default() });
            validate(&all).unwrap_err()
        };
        assert!(bad("b", &["a"]).contains("each other") && bad("x", &["x"]).contains("each other"));
        assert!(bad("x", &["gone"]).contains("unknown profile") && bad("x", &["base"]).contains("base"));
        assert!(bad("x", &["go"; 11]).contains("includes"));
    }

    #[test]
    fn values_cannot_break_out_of_their_line() {
        assert_eq!(env_line("A", r#"x" B="$(id) ${HOME} \"#), "ENV A=\"x\\\" B=\\\"\\$(id) \\${HOME} \\\\\"\n");
        assert_eq!(env_line("PATH", "/a:${PATH}:$PATH:$HOME"), "ENV PATH=\"/a:${PATH}:${PATH}:\\$HOME\"\n");
        let evil = custom(Profile { setup: "\"]\nRUN evil\n\u{2028}ENV X=1".into(), ..Default::default() }).dockerfile("");
        assert_eq!(evil.lines().count(), 3);
        let args: Vec<String> = serde_json::from_str(evil.lines().last().unwrap().strip_prefix("RUN ").unwrap()).unwrap();
        assert_eq!(args[4], "\"]\nRUN evil\n\u{2028}ENV X=1");
    }

    #[test]
    fn presets_are_complete() {
        let d = of_preset("node").dockerfile("");
        for part in ["deb.nodesource.com", "corepack enable", "npm install -g --force pnpm", "npm -v && pnpm -v", "build-essential"] {
            assert!(d.contains(part), "{part}");
        }
        assert!(d.lines().last().unwrap().contains("pnpm -v"));
        let d = of_preset("rust").dockerfile("runner");
        assert!(d.contains("ENV RUSTUP_HOME=\"/opt/rustup\"\nENV CARGO_HOME=\"/opt/cargo\"\nENV PATH=\"/opt/cargo/bin:${PATH}:/cache/cargo/bin\"\n"));
        assert!(d.contains("clippy") && d.contains("rustfmt") && d.ends_with("USER runner\n"));
        assert!(of_preset("python").dockerfile("").contains("python3-venv"));
        let both = of_preset("node-rust").dockerfile("");
        assert!(both.contains("pnpm -v") && both.contains("cargo --version"));
        for (id, part) in [
            ("go", "go.dev/dl/"),
            ("java", "/opt/gradle"),
            ("dotnet", "dotnet-install.sh"),
            ("php", "sha384sum -c"),
            ("ruby", "ruby-full"),
            ("flutter", "flutter precache"),
            ("docker", "docker-buildx"),
            ("node-docker", "docker-compose"),
            ("node-docker", "setup_24.x"),
            ("node-rust", "setup_24.x"),
            ("tauri", "setup_22.x"),
            ("tauri", "npm install -g --force pnpm"),
            ("tauri", "libwebkit2gtk-4.1-dev"),
            ("tauri", "ENV CARGO_HOME="),
            ("tauri", "pkg-config --exists webkit2gtk-4.1 gtk+-3.0"),
            ("playwright", "setup_24.x"),
            ("playwright", "install --with-deps"),
            ("cpp", "ninja-build"),
            ("android", "sdkmanager --licenses"),
        ] {
            assert!(of_preset(id).dockerfile("").contains(part), "{id}");
        }
        for p in PRESETS {
            assert!(valid_id(p.id) && p.apt.iter().all(|a| valid_package(a)) && p.env.iter().all(|(k, _)| valid_env_name(k)), "{}", p.id);
        }
    }

    /// What docker needs to read it, and that a broken installation fails the build.
    #[test]
    fn preset_dockerfiles_are_well_formed() {
        for p in PRESETS.iter().filter(|p| p.id != BASE) {
            let d = of_preset(p.id).dockerfile("");
            let lines: Vec<&str> = d.lines().collect();
            assert_eq!(lines[..2], ["FROM me/runner:1", "USER root"], "{}", p.id);
            let mut last = String::new();
            for l in &lines[2..] {
                if let Some(run) = l.strip_prefix("RUN ") {
                    let args: Vec<String> = serde_json::from_str(run).unwrap();
                    assert_eq!(args[..4], ["/bin/bash", "-exo", "pipefail", "-c"], "{}", p.id);
                    assert!(args.len() == 5 && !args[4].trim().is_empty(), "{}: empty RUN", p.id);
                    last = args[4].clone();
                } else {
                    let (name, value) = l.strip_prefix("ENV ").and_then(|e| e.split_once('=')).unwrap_or_else(|| panic!("{}: {l}", p.id));
                    assert!(valid_env_name(name) && value.len() > 2 && value.starts_with('"') && value.ends_with('"'), "{}: {l}", p.id);
                }
            }
            assert!(lines.last().unwrap().starts_with("RUN "), "{}", p.id);
            assert_eq!(Some(&last.as_str()), p.verify.last(), "{} ends with its check", p.id);
            // what CI builds is the same, with the name of the image in front
            let printed = print_dockerfile(p.id, "").unwrap();
            assert!(printed.starts_with(&format!("# rm-profile-{}:", p.id)) && printed.contains("\nFROM myoung34/github-runner:latest\n"), "{printed}");
            assert_eq!(printed.lines().count(), lines.len() + 1);
        }
        assert_eq!((print_dockerfile(BASE, ""), print_dockerfile("nope", "")), (None, None));
        let ids: Vec<String> = serde_json::from_str(&print_presets()).unwrap();
        assert_eq!(ids.len(), PRESETS.len() - 1);
    }

    #[test]
    fn a_copy_of_a_preset_is_a_valid_profile() {
        for p in PRESETS {
            let c = p.as_profile();
            assert_eq!(validate(&[("copy".to_string(), c.clone())].into()), Ok(()), "{}", p.id);
            if p.id != BASE {
                let d = custom(c).dockerfile("");
                assert!(d.lines().last().unwrap().contains(p.verify.last().unwrap().split(' ').next().unwrap()), "{}", p.id);
            }
        }
        // the copy still uses the cached CARGO_HOME
        let rust = preset("rust").unwrap().as_profile();
        assert!(rust.cargo_target && !rust.env.contains_key("CARGO_HOME") && rust.env.contains_key("RUSTUP_HOME"));
    }

    #[test]
    fn only_an_unchanged_preset_has_a_ready_image() {
        let usual = Config::default().image;
        let r = |id: &str, image: Option<&str>| Recipe::new(&[("mine".to_string(), Profile::default())].into(), id, image, &usual).unwrap();
        if cfg!(target_arch = "x86_64") {
            let hash = r("go", None).image().replace("rm-profile-go:", "");
            assert_eq!(r("go", None).prebuilt(), Some(format!("ghcr.io/jonathansigg/runner-manager-profile-go:{hash}")));
        }
        assert_eq!((r("go", Some("me/r:1")).prebuilt(), r("mine", None).prebuilt()), (None, None));
    }

    #[test]
    fn finds_a_free_id() {
        let mine: BTreeMap<String, Profile> = [("bun".to_string(), Profile::default())].into();
        for (from, to) in [("zig", "zig"), ("bun", "bun-2"), ("go", "go-2"), ("My Profile!", "my-profile"), ("äö", "profile"), ("", "profile")] {
            assert_eq!(free_id(&mine, from), to);
        }
        let long = free_id(&mine, &"x-".repeat(60));
        assert!(valid_id(&long), "{long}");
    }

    /// Only the syntax: the sources cannot be reached from a test.
    #[cfg(unix)]
    #[test]
    fn preset_scripts_are_valid_bash() {
        for s in PRESETS.iter().flat_map(|p| p.setup.iter().chain(p.verify)) {
            let mut c = Command::new("bash");
            c.args(["-n", "-c", s]);
            let o = sys::run(c, None).unwrap();
            assert!(o.ok, "{s}: {}", o.text());
        }
    }

    #[test]
    fn the_tag_follows_the_recipe() {
        let p = Profile { apt: vec!["jq".into()], ..Default::default() };
        let tag = custom(p.clone()).image();
        assert_eq!(tag, custom(p.clone()).image());
        // a name for people changes nothing
        assert_eq!(tag, custom(Profile { label: "X".into(), description: "Y".into(), ..p.clone() }).image());
        assert!(tag.starts_with("rm-profile-mine:") && tag.len() == "rm-profile-mine:".len() + 12, "{tag}");
        let others = [
            Profile { apt: vec!["curl".into()], ..p.clone() },
            Profile { setup: "true".into(), ..p.clone() },
            Profile { verify: "jq --version".into(), ..p.clone() },
            Profile { env: [("A".to_string(), "1".to_string())].into(), ..p.clone() },
            Profile { base: Some("x:1".into()), ..p.clone() },
        ];
        let mut all: Vec<String> = others.into_iter().map(|p| custom(p).image()).chain([tag]).collect();
        all.sort();
        all.dedup();
        assert_eq!(all.len(), 6);
        assert_ne!(of_preset("node").image(), of_preset("rust").image());
    }

    #[test]
    fn profiles_are_validated() {
        let check = |id: &str, p: Profile| validate(&[(id.to_string(), p)].into());
        for id in ["mine", "a", "node-20", "x1"] {
            assert_eq!(check(id, Profile::default()), Ok(()), "{id}");
        }
        for id in ["", "Mine", "a b", "-a", "a-", "a/b", "a:b", "ä", "node", "base", &"x".repeat(41)] {
            assert!(check(id, Profile::default()).is_err(), "{id}");
        }
        let apt = |a: &str| check("x", Profile { apt: vec![a.into()], ..Default::default() }).is_ok();
        for a in ["g++", "libssl-dev", "libc6:i386", "python3.12", "7zip"] {
            assert!(apt(a), "{a}");
        }
        for a in ["", "a b", "a;b", "$(id)", "a\nb", "-oX", "curl-", "A", "a=1", "a/b", "../x.deb"] {
            assert!(!apt(a), "{a}");
        }
        let env = |k: &str, v: &str| check("x", Profile { env: [(k.to_string(), v.to_string())].into(), ..Default::default() }).is_ok();
        assert!(env("A_1", "any \"thing\" $x \\") && env("_a", "") && env("PATH", "/x:$PATH"));
        assert!(!env("1A", "") && !env("", "") && !env("A-B", "") && !env("A B", "") && !env("A=B", ""));
        assert!(!env("A", "x\nRUN y") && !env("A", "\0") && !env("A", "x\ry") && !env("PATH", "/x"));
        let setup = |s: String| check("x", Profile { setup: s, ..Default::default() }).is_ok();
        assert!(setup("x".repeat(8192)) && !setup("x".repeat(8193)) && !setup("a\0b".into()) && setup("a\n\tb".into()));
        assert!(check("x", Profile { base: Some("a b".into()), ..Default::default() }).is_err());
        assert!(check("x", Profile { base: Some("--x".into()), ..Default::default() }).is_err());
        assert!(check("x", Profile { label: "a\nb".into(), ..Default::default() }).is_err());
        assert!(check("x", Profile { description: "x".repeat(501), ..Default::default() }).is_err());
        assert!(check("x", Profile { verify: "x".repeat(MAX_VERIFY + 1), ..Default::default() }).is_err());
        let source = |repo: &str, path: &str, sha: &str| {
            let source = Some(Source { repo: repo.into(), path: path.into(), sha256: sha.into(), ..Default::default() });
            check("x", Profile { source, ..Default::default() }).is_ok()
        };
        let sha = "0a".repeat(32);
        assert!(source("o/r", "a/b.json", &sha) && !source("o/r", "a/b.json", "0a") && !source("o", "a/b.json", &sha) && !source("o/r", "../b.json", &sha));
        assert!(validate(&(0..=MAX_PROFILES).map(|n| (format!("p{n}"), Profile::default())).collect()).is_err());
    }

    #[test]
    fn builds_once_and_waits_after_a_failure() {
        let t = Instant::now();
        let b = |state, ended| Build { state, log: VecDeque::new(), error: String::new(), ended };
        let mut s = Builds::default();
        // docker has not answered yet
        assert!(!s.wanted("i", false, t));
        s.local = Some(parse_images("rm-profile-a:1|2026-12-29 10:00:00 +0000 UTC\nrm-profile-a:<none>|x\nother:1|x\nrm-profile-b:2|\n"));
        assert_eq!(s.local, Some([("rm-profile-a:1".to_string(), Some(1798538400)), ("rm-profile-b:2".to_string(), None)].into()));
        assert!(s.wanted("i", false, t));
        assert!(!s.wanted("rm-profile-a:1", false, t));
        assert!(s.wanted("rm-profile-a:1", true, t));
        s.builds.insert("i".into(), b(BuildState::Building, t));
        assert!(!s.wanted("i", false, t) && !s.wanted("i", true, t));
        s.builds.insert("i".into(), b(BuildState::Failed, t));
        assert!(!s.wanted("i", false, t + RETRY - Duration::from_secs(1)));
        assert!(s.wanted("i", false, t + RETRY));
        assert!(s.wanted("i", true, t));
        // built, then removed by someone else
        s.builds.insert("i".into(), b(BuildState::Done, t));
        assert!(s.wanted("i", false, t));
    }

    #[test]
    fn long_errors_keep_both_ends() {
        assert_eq!(shorten("abc"), "abc");
        let s = shorten(&format!("The command {} returned a non-zero code: 100", "ä".repeat(900)));
        assert!(s.starts_with("The command ä") && s.ends_with("non-zero code: 100") && s.chars().count() < 300);
    }
}
