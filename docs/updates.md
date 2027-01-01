# Updates of the terminal cleaner

This is about the Bash command `cleancodeshit` (short name `ccsh`) on macOS and Linux.

## What it does

- After a normal run in a terminal, one line says when a newer version is out.
- `cleancodeshit update` installs it. `cleancodeshit update --check` only looks.
- Nothing is ever installed without that command.

## The daily check

A normal run on a terminal asks GitHub in the background, at most once a day, which version is the latest. The cleaner never waits for the answer. When GitHub is slow or out of reach, nothing is shown and the run goes on as always. The notice comes at the end of that run or the next one.

The first run does not ask. It only says that later runs will.

There is no check with `--list`, `--dry-run` or `--yes`, or when the input or output is not a terminal. `--list` and `--dry-run` still change nothing at all.

**What the check sends.** One HTTPS request to `https://github.com/bankerneel/cleancodeshit/releases/latest`, which names itself `cleancodeshit`. It holds no version, no system, no item and no id. As with any request, GitHub sees your IP address. The project gets nothing.

**What is kept.** One small file, `update-check`, in the log folder: `~/Library/Logs/cleancodeshit` on macOS, `$XDG_STATE_HOME/cleancodeshit` (default `~/.local/state/cleancodeshit`) on Linux. It holds the time of the last check and the version GitHub named. If it cannot be written, there is no check. A check that fails, or that ends because you closed the terminal, counts for that day.

**Turn it off.** Put this line in `~/.config/cleancodeshit/config` (or `$XDG_CONFIG_HOME/cleancodeshit/config`):

```
update_check=off
```

Or set `CLEANCODESHIT_NO_UPDATE_CHECK=1`. The `update` command still works, because you ask for it.

## What `update` does

It depends on how your copy was installed.

| Your copy | What happens |
| --- | --- |
| From Homebrew | It runs `brew update` and `brew upgrade bankerneel/tap/cleancodeshit` with the same Homebrew |
| From an Arch package | It changes nothing and says how to build the new package |
| `~/.local/bin/cleancodeshit`, from `install.sh` | It replaces that file |
| Anything else | It refuses and says where the new version is |

**What `update` sends.** The same request as the daily check. For a copy from `install.sh` it also downloads the two files of the release, which GitHub serves from its file host, and asks GitHub for the build record by the SHA-256 of the new file. For a Homebrew copy, Homebrew uses the network in its own way.

It never asks for administrator rights. It never installs the same or an older version.

## How a download is checked

For a copy from `install.sh`, the new file is put in place only after all of this:

1. It came over HTTPS from this repository's release.
2. Its SHA-256 matches the published `cleancodeshit.sha256`.
3. GitHub has a build record (an artifact attestation) of exactly this SHA-256 for this repository.
4. The version written in it is the version of the release.

Then one rename replaces the old file. If anything fails, the old file stays as it was. A cleaner that is running keeps the old version until it ends.

**How strong that is.** The checksum lies next to the file, so it only finds a damaged download. The build record is stronger: a workflow run of this repository makes it, and somebody who can merely swap the files of a release cannot store one. It does not help when somebody has full write access to the repository or controls its workflows. `update` also takes GitHub's word that the record exists, and does not check the signature in it, because that needs a tool most computers do not have. With the [GitHub CLI](https://cli.github.com) you can check it yourself:

```sh
gh attestation verify ~/.local/bin/cleancodeshit --repo bankerneel/cleancodeshit
```
