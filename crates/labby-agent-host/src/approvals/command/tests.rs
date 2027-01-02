use super::{GENERAL, action, is_general, paths};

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
fn any_other_command_is_named_by_all_its_words() {
    for command in [
        "mytool build",
        "mytool build --release src/a.rs",
        "just lint",
        "make lint deploy",
        "cp dist/app bin",
        "eslint src api",
        "make deploy.prod",
        "mix deps.get",
        "mix ecto.drop",
        "prettier --check src/a.ts",
        "pytest @args.txt",
        "git branch -v x",
        "gh pr view --json title --jq env",
        "git push origin x",
        "git push --dry-run",
        "git reset HEAD a",
        "git stash",
        "gh pr merge 12",
        "pnpm test --bail",
        "uniq a b",
        "cargo test --target-dir x",
        "go test --coverprofile x",
        "pip list --log x",
        "git branch x",
        "cp a b",
        "git checkout -b x",
        "git checkout x",
        "git switch -c x",
        "git push -u origin x",
        "git pull --ff-only",
        "git fetch --quiet",
        "ls -L a",
    ] {
        named(command, command);
        assert!(!is_general(command), "{command}");
    }
    named("  mytool\t build  x ", "mytool build x");
    named("cargo test -p made-up --release", "cargo test");
    named("pnpm test src/a.test.ts", "pnpm test");
}

#[test]
fn a_general_rule_is_named_as_its_own_command_is() {
    for known in GENERAL {
        named(known.name, known.name);
    }
}

#[test]
fn a_command_that_deletes_or_stops_something_has_no_name() {
    nameless(&[
        "rm a",
        "rmdir a",
        "truncate -s0 a",
        "kill 1",
        "pkill a",
        "reboot",
        "mkfs.ext4 disk",
        "dropdb made-up",
        "zfs destroy made-up",
        "aws s3 rm made-up",
        "gh repo delete x --yes",
        "gh release delete v1 --yes",
        "gh cache delete --all",
        "cargo remove made-up",
    ]);
}

#[test]
fn a_program_that_a_wrapper_this_list_does_not_know_runs_is_still_refused() {
    nameless(&[
        "mywrap sudo ls",
        "mywrap -q bash x",
        "mywrap rm a",
        "mywrap deploy",
        "pnpm --filter web exec tsc",
        "npm -w web run build",
        "yarn workspace web exec tsc",
        "mix do run x",
        "noglob made-up",
        "run-parts d",
    ]);
}

#[test]
fn a_program_that_shows_keys_has_no_name() {
    nameless(&[
        "printenv",
        "security find-generic-password -w",
        "gpg --decrypt a",
    ]);
}

#[test]
fn a_name_with_a_sign_in_it_is_also_looked_at_whole() {
    let words: Vec<&str> = paths("cat a,b --to=c:d").collect();
    for word in ["a,b", "a", "--to=c:d", "c:d", "d"] {
        assert!(words.contains(&word), "{word} in {words:?}");
    }
}

#[test]
fn a_gh_command_is_named_by_its_area_and_action() {
    named("gh pr view 12", "gh pr view");
    named("gh pr list --state open -L 5", "gh pr list");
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
        "xvfb-run npm test",
        "vite-node a.ts",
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
        "tree -o x",
        "sort -o x y",
        "uv tree --python ./x",
        "go build --ldflags=-extld=./x",
        "go build -ldflags=-extld=./x",
        "cloc --extract-with=./x a",
    ]);
    // These only look like one.
    named("git log --reverse", "git log");
    named("git diff --stat --cached", "git diff");
    named("pip list --outdated", "pip list");
    named("docker ps --filter name=x", "docker ps");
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
        "git reset --merge",
        "git reset --keep x",
        "git stash clear",
        "git stash drop",
        "git stash -q pop",
        "git branch -D x",
        "git branch -rd x",
        "git branch --delete x",
        "git branch -M x",
        "git tag -d x",
        "git checkout .",
        "git checkout a.txt",
        "git checkout -f x",
        "git checkout -- a",
        "git switch --discard-changes x",
        "git restore a",
        "git rm a",
        "git worktree remove x",
        "git worktree prune",
        "git reflog expire --all",
        "git merge -s x y",
        "git merge --strategy x y",
        "git pull -X x",
        "git merge --abort",
        "git cherry-pick --ab",
        "git revert --skip",
        "git fetch --prune",
        "git fetch -f",
        "git fetch origin +a:b",
        "git checkout --ours x",
        "git checkout :x",
        "git checkout HEAD :",
    ]);
}
