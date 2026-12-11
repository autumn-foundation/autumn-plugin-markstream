//! The tasks of this repository. Each CI step runs one of them.

use crate::{SELF_CHECK, Step, Task};

mod vendor;

/// The tasks, in the order of `cargo xtask list`.
pub const TASKS: &[Task] = &[
    Task {
        name: "fmt",
        about: "Check the format.",
        steps: &[Step::Cargo(&["fmt", "--check"])],
    },
    Task {
        name: "clippy",
        about: "Lint each target with warnings denied.",
        steps: &[Step::Cargo(&[
            "clippy",
            "--locked",
            "--all-targets",
            "--",
            "-D",
            "warnings",
        ])],
    },
    Task {
        name: "self-check",
        about: "Lint and test the xtask crate: the task table and the CI guards.",
        steps: SELF_CHECK,
    },
    Task {
        name: "test",
        about: "Run each test: unit, integration and doc tests.",
        steps: &[Step::Cargo(&["test", "--locked"])],
    },
    Task {
        name: "coverage",
        about: "Run the library tests with coverage. Fail under 85% of the lines.",
        steps: &[Step::Cargo(&[
            "llvm-cov",
            "--locked",
            "--lib",
            "--ignore-filename-regex",
            "test_support",
            "--fail-under-lines",
            "85",
        ])],
    },
    Task {
        name: "msrv",
        about: "Check each target on the MSRV toolchain (1.97).",
        steps: &[Step::Toolchain(
            "1.97.0",
            &["check", "--locked", "--all-targets"],
        )],
    },
    Task {
        name: "js",
        about: "Run the core.js unit tests.",
        steps: &[Step::Cmd("node", &["--test", "tests/js/*.test.mjs"])],
    },
    Task {
        name: "e2e-setup",
        about: "Install Playwright and Chromium (with system packages).",
        steps: &[
            Step::Cmd("npm", &["install", "--no-save", "playwright@1.56.1"]),
            Step::Cmd("npx", &["playwright", "install", "--with-deps", "chromium"]),
        ],
    },
    Task {
        name: "e2e",
        about: "Build the demo and run the browser test, without and with a CSP nonce. Run e2e-setup first.",
        steps: &[
            Step::Cargo(&["build", "--locked", "--example", "markstream_demo"]),
            Step::Cmd("node", &["tests/e2e/demo.e2e.mjs"]),
            Step::CmdEnv("node", &[("CSP_NONCE", "1")], &["tests/e2e/demo.e2e.mjs"]),
        ],
    },
    Task {
        name: "vendor",
        about: "Download the pinned npm tarballs and write the vendored files, the manifest and src/vendored.rs.",
        steps: &[Step::Run("vendor", vendor::run)],
    },
    Task {
        name: "vendor-check",
        about: "Vendor again and fail on a changed or new file.",
        steps: &[
            Step::Task("vendor"),
            Step::Run("unchanged", vendor::unchanged),
        ],
    },
    Task {
        name: "pre-commit",
        about: "Run fmt, clippy, test, self-check and js. The git hook runs this task.",
        steps: &[
            Step::Task("fmt"),
            Step::Task("clippy"),
            Step::Task("test"),
            Step::Task("self-check"),
            Step::Task("js"),
        ],
    },
];

/// The tasks of `cargo xtask ci`, in the order of the CI jobs.
pub const CI: &[&str] = &[
    "fmt",
    "clippy",
    "self-check",
    "test",
    "coverage",
    "msrv",
    "js",
    "e2e-setup",
    "e2e",
    "vendor-check",
];

/// The tasks that only run locally. CI does not run them.
pub const LOCAL: &[&str] = &["vendor", "pre-commit"];
