package config

// CheckoutPath is where [CheckoutTask] puts the code. It's in the folder every task in a run shares, so tasks that
// depend on the checkout task can read it from here.
const CheckoutPath = "/gofer/run/repo"

// The Rust SDK carries the same script, and a test there checks this file still has it word for word, so change both.
const checkoutScript = `set -eu

# The Github extension names the commit for the runs it starts. Other runs build COMMIT, which is main unless the run
# passes its own with -v COMMIT=<branch, tag or commit>.
COMMIT="${GOFER_EXTENSION_GITHUB_SHA:-$COMMIT}"

# The token goes through a credential helper rather than the URL. A token in the URL gets saved in .git/config, where
# every later task that reads the checkout could see it.
TOKEN="${GOFER_EXTENSION_GITHUB_TOKEN:-${GIT_TOKEN:-}}"
if [ -n "$TOKEN" ]; then
    export GIT_TOKEN="$TOKEN"
    export GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=credential.helper
    export GIT_CONFIG_VALUE_0='!f() { echo username=x-access-token; echo "password=$GIT_TOKEN"; }; f'
fi

if [ -n "${DEPLOY_KEY:-}" ]; then
    # Turning off host key checking instead would let anyone who can intercept the connection hand over any code.
    if [ -z "${KNOWN_HOSTS:-}" ]; then
        echo "DEPLOY_KEY is set without KNOWN_HOSTS; give the task the git host's SSH keys too" >&2
        exit 1
    fi

    mkdir -p ~/.ssh
    umask 077
    # Gofer trims trailing newlines from secrets, and ssh won't read a key that doesn't end in one.
    printf '%s\n' "$DEPLOY_KEY" > ~/.ssh/deploy_key
    printf '%s\n' "$KNOWN_HOSTS" > ~/.ssh/known_hosts
    export GIT_SSH_COMMAND="ssh -i $HOME/.ssh/deploy_key -o IdentitiesOnly=yes"
fi

echo "fetching $COMMIT from $REPO_URL into /gofer/run/repo"
git init -q /gofer/run/repo
cd /gofer/run/repo
git fetch -q --depth 1 "$REPO_URL" "$COMMIT"
git checkout -q FETCH_HEAD
echo "checked out $(git rev-parse HEAD)"`

// CheckoutTask makes a task that fetches one commit of a git repository into [CheckoutPath], so the tasks that depend
// on it can build and test it from there. Only the checkout task needs git or the repository's credentials.
//
// Runs the Github extension starts get the commit that started them, and the extension's token to read the
// repository with. Any other run gets main, or whatever it passes with `-v COMMIT=<branch, tag or commit>`.
//
// For a private repository without the extension, give the task a token as GIT_TOKEN, or a read-only deploy key as
// DEPLOY_KEY with the git host's SSH keys as KNOWN_HOSTS and an SSH repoURL like "git@github.com:org/repo.git":
//
//	CheckoutTask("checkout", "git@github.com:my-org/my-repo.git").
//		Variables(map[string]string{
//			"DEPLOY_KEY":  PipelineSecret("deploy_key"),
//			"KNOWN_HOSTS": PipelineObject("known_hosts"),
//		})
//
// It's a normal task, so the other methods, like DependsOn and Timeout, work on it too.
//
// Example:
//
//	pipeline.Task(CheckoutTask("checkout", "https://github.com/my-org/my-repo.git"))
//	pipeline.Task(NewTask("test", "golang:1").
//		DependsOn("checkout", RequiredParentStatusSuccess).
//		Script("cd " + CheckoutPath + " && go test ./..."))
func CheckoutTask(id, repoURL string) *TaskWrapper {
	return NewTask(id, "alpine:3.22").
		Description("Fetches the commit being built into " + CheckoutPath).
		Run("apk add --no-cache git openssh-client").
		Variables(map[string]string{"REPO_URL": repoURL, "COMMIT": "main"}).
		Script(checkoutScript)
}
