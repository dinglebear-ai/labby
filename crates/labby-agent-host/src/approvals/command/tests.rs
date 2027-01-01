use super::action;

fn named(command: &str, name: &str) {
    assert_eq!(action(command).as_deref(), Some(name), "{command}");
}

fn nameless(commands: &[&str]) {
    for command in commands {
        assert_eq!(action(command), None, "{command}");
    }
}

#[test]
fn a_command_is_named_by_its_program_and_action() {
    named("git status --short", "git status");
    named("git log --oneline -5", "git log");
}

#[test]
fn a_plain_program_is_named_alone() {
    named("ls -la build", "ls");
    named("  cat\tnotes.txt ", "cat");
    named("grep -rnc needle src", "grep");
}

#[test]
fn another_programs_action_is_part_of_its_name() {
    named("mytool build", "mytool build");
    named("mytool build --release src/a.rs", "mytool build");
    named("cargo test -p made-up", "cargo test");
    named("pnpm test", "pnpm test");
    named("just lint", "just lint");
    named("prettier --check src/a.ts", "prettier");
    // The program alone would also allow `mytool delete`.
    nameless(&["mytool --verbose delete", "mytool ./x delete"]);
}

#[test]
fn a_gh_command_is_named_by_three_words() {
    named("gh pr view 12", "gh pr view");
    named("gh pr merge 12", "gh pr merge");
    nameless(&[
        "gh pr",
        "gh api repos/x",
        "gh auth token",
        "gh extension exec x",
        "gh alias set a b",
    ]);
}

#[test]
fn a_chained_or_rewritten_command_has_no_name() {
    nameless(&[
        "git status; rm -rf x",
        "git status && rm x",
        "git status || rm x",
        "git status | sh",
        "git status & rm x",
        "git status\nrm x",
        "git status\rrm x",
        "git status $(rm x)",
        "git status `rm x`",
        "git status $HOME",
        "cat a > b",
        "cat < b",
        "ls {a,b}",
        "ls (a)",
        "git fetch \"--upload-pack=x\"",
        "git fetch '--upload-pack=x'",
        "\\sudo ls",
        "ls *",
        "ls a?",
        "ls [a]",
        "ls #x",
        "ls !x",
        "",
        "   ",
    ]);
}

#[test]
fn a_command_with_characters_that_only_look_plain_has_no_name() {
    nameless(&[
        "ls\u{a0}x",
        "ls\u{2028}rm",
        "gіt status",
        "ls \u{7f}",
        "ls\u{0}x",
        "ls\u{b}x",
    ]);
}

#[test]
fn a_wrapper_has_no_name() {
    nameless(&[
        "sudo ls",
        "doas ls",
        "env ls",
        "env FOO=1 ls",
        "FOO=1 ls",
        "xargs ls",
        "timeout 5 ls",
        "nice ls",
        "nohup ls",
        "setsid ls",
        "stdbuf -o0 ls",
        "flock /tmp/l ls",
        "time ls",
        "command ls",
        "exec ls",
        "eval ls",
        "ssh host ls",
        "watch ls",
        "bash x",
        "sh -c ls",
        "busybox sh",
        "nix run x",
        "systemd-run ls",
        "tmux new-session ls",
        "npx prettier .",
        "uvx x",
        "docker run alpine",
        "docker compose up",
        "find . -delete",
        "rg --pre /tmp/x secret .",
        "tar --to-command=x -xf a.tar",
        "sed -n 1p f",
        "awk 1 f",
        "rsync -e x a b",
        "vim f",
        "less f",
        "curl x.example",
    ]);
}

#[test]
fn a_program_that_runs_a_file_has_no_name_in_any_version() {
    nameless(&[
        "node a.js",
        "python a.py",
        "python3 a.py",
        "python3.12 a.py",
        "perl5.36 a",
        "ruby a.rb",
        "deno eval x",
        "bun test",
        "php a.php",
    ]);
}

#[test]
fn a_program_given_by_a_path_or_in_capitals_has_no_name() {
    nameless(&[
        "./ls",
        "/tmp/ls",
        "scripts/check",
        "~/bin/x",
        "../ls",
        "SUDO ls",
        "Bash x",
        "bash.exe x",
        "run.sh",
    ]);
}

#[test]
fn an_action_that_runs_or_installs_something_has_no_name() {
    nameless(&[
        "pnpm exec tsc",
        "pnpm dlx x",
        "npm run build",
        "npm install x",
        "npm x y",
        "uv run x.py",
        "go run .",
        "go generate",
        "cargo run",
        "cargo install x",
        "pip install x",
        "brew install x",
        "pnpm node a.js",
        "yarn bash",
        "mytool sudo",
        "git submodule foreach x",
        "git rebase main",
        "git bisect run x",
        "git grep -O x",
        "git config core.hooksPath x",
        "git remote add x y",
        "git difftool",
        "git my-alias",
        "git -C /repo status",
        "git --no-pager log",
        "git",
        "kubectl exec pod",
        "kubectl apply -f x",
    ]);
}

#[test]
fn an_option_that_runs_a_program_takes_the_name_away_however_it_is_spelled() {
    nameless(&[
        "git fetch --upload-pack=x r",
        "git fetch --upload-pa=x r",
        "git fetch --u x r",
        "git push --receive-p=x",
        "git push --exe=x",
        "git clone -u x r c",
        "git clone -qu x r c",
        "git clone -c core.hooksPath=x r c",
        "git clone --template=x r c",
        "git clone ext::x c",
        "git log --output=x",
        "git diff --output x HEAD",
        "git diff --ext-diff",
        "go test -exec x",
        "go build -toolexec=x",
        "go test --exec x",
        "make test SHELL=x",
        "make test -f x",
        "make test -C x",
        "make test --eval=x",
        "cargo test --config x",
        "cargo test --manifest-path x",
        "npm test --script-shell=x",
        "pnpm test --dir x",
        "kubectl get pods --kubeconfig=x",
        "mytool build --exec x",
    ]);
    // These only look like one.
    named("git log --reverse", "git log");
    named("git diff --stat --cached", "git diff");
    named("pip list --outdated", "pip list");
}

#[test]
fn a_git_command_that_throws_work_away_has_no_name() {
    nameless(&[
        "git push --force",
        "git push -f",
        "git push -qf origin x",
        "git push --force-with-lease",
        "git push origin +x",
        "git push origin :x",
        "git push --delete origin x",
        "git push --mirror",
        "git reset --hard",
    ]);
    named("git push origin x", "git push");
    named("git push --dry-run", "git push");
    named("git reset HEAD a", "git reset");
}
