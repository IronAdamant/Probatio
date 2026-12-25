//! Per-runner strict flag allowlists for `chisel_chain_guard` (`C2-RT-1`, `MR2-S-12`, `MR2-L-4`).
//!
//! Only safe read-only test selection, filtering, and verbosity flags are listed;
//! flags are matched **case-sensitively** (e.g. Maven `-T` threads only, refusing `-t`
//! `--toolchains` and `-b` `--builder`; pytest `-k` only, refusing `-K`; CTest `-R`/`-V` only),
//! and any unlisted flag or arbitrary build goal is refused fail-closed.

#[derive(Clone, Copy)]
pub(crate) enum DoubleDash {
    Deny,
    Libtest,
    FiltersOnly,
    JsRunner,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PositionalPolicy {
    /// Standard repo-contained test filters/paths (or node IDs when `allow_node_id`).
    Standard,
    /// Maven lifecycle goals only (strict safe test/compile allowlist; must run a test goal).
    MvnGoals,
    /// Gradle tasks only (strict safe test/compile allowlist incl. `:subproj:test`; must run a test task).
    GradleTasks,
}

pub(crate) struct RunnerSpec {
    bool_flags: &'static str,
    val_flags: &'static str,
    path_val_flags: &'static str,
    pub(crate) double_dash: DoubleDash,
    pub(crate) allow_node_id: bool,
    pub(crate) allow_mvn_dtest: bool,
    pub(crate) positional: PositionalPolicy,
}

impl RunnerSpec {
    pub(crate) fn has_bool(&self, k: &str) -> bool {
        self.bool_flags.split_ascii_whitespace().any(|f| f == k)
    }
    pub(crate) fn has_val(&self, k: &str) -> bool {
        self.val_flags.split_ascii_whitespace().any(|f| f == k)
    }
    pub(crate) fn has_path_val(&self, k: &str) -> bool {
        self.path_val_flags.split_ascii_whitespace().any(|f| f == k)
    }
}

const fn spec(
    bool_flags: &'static str,
    val_flags: &'static str,
    path_val_flags: &'static str,
    double_dash: DoubleDash,
    allow_node_id: bool,
    allow_mvn_dtest: bool,
    positional: PositionalPolicy,
) -> RunnerSpec {
    RunnerSpec {
        bool_flags,
        val_flags,
        path_val_flags,
        double_dash,
        allow_node_id,
        allow_mvn_dtest,
        positional,
    }
}

pub(crate) const CARGO_TEST: RunnerSpec = spec(
    "--lib --bins --tests --benches --examples --doc --all-targets --workspace --all --no-fail-fast --release --locked --offline --frozen --all-features --no-default-features --no-run -q --quiet -v --verbose -vv",
    "-p --package --bin --test --example --bench --features -j --jobs --color --profile --exclude",
    "",
    DoubleDash::Libtest,
    true,
    false,
    PositionalPolicy::Standard,
);
pub(crate) const CARGO_NEXTEST: RunnerSpec = spec(
    "--lib --bins --tests --all-targets --workspace --no-fail-fast --release --locked --offline --frozen --all-features --no-default-features --no-capture -q --quiet -v --verbose",
    "-p --package --bin --test --features -j --jobs --test-threads --filter-expr --status-level --final-status-level --retries --run-ignored --partition --color --exclude",
    "",
    DoubleDash::FiltersOnly,
    true,
    false,
    PositionalPolicy::Standard,
);
pub(crate) const LIBTEST_SPEC: RunnerSpec = spec(
    "--exact --nocapture --ignored --include-ignored --show-output -q --quiet --list",
    "--test-threads --skip --format --color",
    "",
    DoubleDash::Deny,
    true,
    false,
    PositionalPolicy::Standard,
);
pub(crate) const GO_TEST: RunnerSpec = spec(
    "-v --v -short --short -race --race -failfast --failfast -json --json -cover --cover -fullpath --fullpath",
    "-run --run -skip --skip -count --count -timeout --timeout -parallel --parallel -p --p -tags --tags -bench --bench -benchtime --benchtime -fuzz --fuzz -fuzztime --fuzztime",
    "",
    DoubleDash::Deny,
    false,
    false,
    PositionalPolicy::Standard,
);
pub(crate) const NODE_TEST: RunnerSpec = spec(
    "--test-only --test-force-exit",
    "--test-name-pattern --test-skip-pattern --test-concurrency --test-timeout --test-shard",
    "",
    DoubleDash::Deny,
    false,
    false,
    PositionalPolicy::Standard,
);
pub(crate) const PYTEST: RunnerSpec = spec(
    "-v -vv -vvv -q -qq -x --exitfirst -s --no-header --no-summary -ra -rf -rs -rx --strict-markers --strict-config --ff --failed-first --nf --new-first --lf --last-failed --sw --stepwise --collect-only --co --disable-warnings",
    "-k -m --maxfail --tb --capture --durations -n --timeout --color --verbosity",
    "",
    DoubleDash::Deny,
    true,
    false,
    PositionalPolicy::Standard,
);
pub(crate) const UNITTEST: RunnerSpec = spec(
    "-v --verbose -q --quiet -f --failfast -b --buffer",
    "-k",
    "",
    DoubleDash::Deny,
    false,
    false,
    PositionalPolicy::Standard,
);
pub(crate) const UNITTEST_DISCOVER: RunnerSpec = spec(
    "-v --verbose -q --quiet -f --failfast -b --buffer",
    "-k -p --pattern",
    "-s --start-directory -t --top-level-directory",
    DoubleDash::Deny,
    false,
    false,
    PositionalPolicy::Standard,
);
pub(crate) const NPM_TEST: RunnerSpec = spec(
    "--silent",
    "",
    "",
    DoubleDash::JsRunner,
    false,
    false,
    PositionalPolicy::Standard,
);
pub(crate) const BUN_TEST: RunnerSpec = spec(
    "--bail --only --concurrent --verbose --quiet --dots",
    "--bail --timeout --rerun-each -t --test-name-pattern --max-concurrency",
    "",
    DoubleDash::Deny,
    false,
    false,
    PositionalPolicy::Standard,
);
pub(crate) const JEST: RunnerSpec = spec(
    "--runInBand --run-in-band --verbose --silent --bail --ci --passWithNoTests --pass-with-no-tests --noCache --no-cache --forceExit --force-exit --detectOpenHandles --detect-open-handles --json --colors --noColors --no-colors --expand",
    "-t --testNamePattern --test-name-pattern --testPathPattern --test-path-pattern --maxWorkers --max-workers --testTimeout --test-timeout --bail",
    "",
    DoubleDash::Deny,
    false,
    false,
    PositionalPolicy::Standard,
);
pub(crate) const VITEST: RunnerSpec = spec(
    "--run --silent --bail --passWithNoTests --pass-with-no-tests --no-color --color",
    "-t --testNamePattern --test-name-pattern --testTimeout --test-timeout --bail --maxWorkers --max-workers --minWorkers --min-workers --shard --retry",
    "",
    DoubleDash::Deny,
    false,
    false,
    PositionalPolicy::Standard,
);
pub(crate) const MOCHA: RunnerSpec = spec(
    "--bail -b --invert --check-leaks --forbid-only --forbid-pending --no-colors --colors --recursive --exit --parallel --async-only",
    "-g --grep --fgrep -t --timeout -j --jobs --retries --slow",
    "",
    DoubleDash::Deny,
    false,
    false,
    PositionalPolicy::Standard,
);
pub(crate) const PLAYWRIGHT: RunnerSpec = spec(
    "--list --forbid-only --fail-on-flaky-tests --pass-with-no-tests --quiet --fully-parallel",
    "-g --grep --grep-invert -j --workers -x --max-failures --retries --timeout --shard",
    "",
    DoubleDash::Deny,
    false,
    false,
    PositionalPolicy::Standard,
);
pub(crate) const JS_PASSTHROUGH: RunnerSpec = spec(
    "--run --runInBand --run-in-band --verbose --silent --bail --ci --passWithNoTests --pass-with-no-tests --no-color --color",
    "-t --testNamePattern --test-name-pattern --testTimeout --test-timeout --maxWorkers --max-workers --bail -g --grep",
    "",
    DoubleDash::Deny,
    false,
    false,
    PositionalPolicy::Standard,
);
pub(crate) const DOTNET_TEST: RunnerSpec = spec(
    "--no-build --no-restore --nologo --blame --list-tests",
    "--filter --verbosity -v --configuration --framework --blame-hang-timeout",
    "",
    DoubleDash::Deny,
    false,
    false,
    PositionalPolicy::Standard,
);
pub(crate) const GRADLE: RunnerSpec = spec(
    "--info --quiet -q --stacktrace --rerun-tasks --continue --offline --no-daemon --fail-fast",
    "--tests --max-workers --console",
    "",
    DoubleDash::Deny,
    false,
    false,
    PositionalPolicy::GradleTasks,
);
pub(crate) const MVN: RunnerSpec = spec(
    "-q --quiet -X --debug -B --batch-mode -o --offline -fn --fail-never -ff --fail-fast -fae --fail-at-end -nsu -ntp",
    "-pl --projects -T --threads --color",
    "",
    DoubleDash::Deny,
    false,
    true,
    PositionalPolicy::MvnGoals,
);
pub(crate) const PHPUNIT: RunnerSpec = spec(
    "--stop-on-failure --stop-on-error --stop-on-defect --testdox --do-not-cache-result --no-coverage --display-warnings",
    "--filter --testsuite --group --exclude-group --colors",
    "",
    DoubleDash::Deny,
    false,
    false,
    PositionalPolicy::Standard,
);
pub(crate) const CTEST: RunnerSpec = spec(
    "--output-on-failure -V --verbose -VV --extra-verbose -Q --quiet --stop-on-failure --rerun-failed --progress",
    "-R --tests-regex -E --exclude-regex -L --label-regex -LE --label-exclude -j --parallel --timeout --repeat --no-tests",
    "",
    DoubleDash::Deny,
    false,
    false,
    PositionalPolicy::Standard,
);
pub(crate) const RSPEC: RunnerSpec = spec(
    "--fail-fast --no-color --color --profile --dry-run --only-failures --next-failure",
    "--example --tag -t --order --seed --format",
    "",
    DoubleDash::Deny,
    true,
    false,
    PositionalPolicy::Standard,
);
pub(crate) const MIX_TEST: RunnerSpec = spec(
    "--trace --color --no-color --failed --stale --no-start --no-compile --no-deps-check --warnings-as-errors --raise",
    "--only --exclude --include --max-failures --max-cases --seed --timeout --partitions",
    "",
    DoubleDash::Deny,
    true,
    false,
    PositionalPolicy::Standard,
);
