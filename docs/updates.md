# Updates

- [The terminal cleaner](#the-terminal-cleaner): the Bash command `cleancodeshit` (short name `ccsh`) on macOS and Linux.
- [The desktop app](#the-desktop-app): the 2.0 preview on macOS, Windows and Linux.

# The terminal cleaner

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

# The desktop app

The app says when a newer version is out. **Install and restart** then loads it, checks it and puts it in place. Without that button nothing is downloaded or installed.

The button needs a signed release. The project has no update key yet, so for now the app opens the release page in your browser instead. See [the update key](#the-update-key-for-the-maintainer).

**When it asks.** Once a day at most, when the app starts, and whenever you choose **Check for updates** under More. The first start does not ask. It only says that later starts will. With nothing new, and when GitHub is out of reach, the daily check stays silent. The sample mode never asks.

**What it sends.** One HTTPS request to `https://api.github.com/repos/bankerneel/cleancodeshit/releases`, made with the `curl` of your system. Without one, there is no check. It names itself `cleancodeshit`. It holds no version, no system, no item and no id. When you press **Install and restart**, the app asks GitHub in the same way for the file for your system and its signature. GitHub sends those from its file host. As with any request, GitHub sees your IP address. The project gets nothing. The window itself has no network access: it gets only the version number and how far the download is.

**What it offers.** The highest desktop version in that list that is newer than yours. A preview is offered only when you run a preview.

**What is kept.** One small file, `updates`, in the app's configuration folder `app.cleancodeshit.desktop`: in `~/Library/Application Support` on macOS, `%APPDATA%` on Windows, and `$XDG_CONFIG_HOME` (default `~/.config`) on Linux. It holds the time of the last check, the newest version and the size of its file, or only `off`. If it cannot be written, there is no daily check, and when it cannot be read, that counts as off. A check that fails counts for that day.

**Turn it off.** Choose **Turn off** in the message of the first start, or clear **Look for updates daily** under More.

## What an install does

| Your copy | What happens |
| --- | --- |
| macOS, from the `.dmg` | The app in its folder is swapped for the new one. If you may not change that folder, or the app runs from the disk image, it points to the release page |
| Windows, from the installer | The new installer runs, closes the app and opens it again. For an install for all users, Windows asks for approval. If you refuse, the app stays closed and is not changed. Open it again yourself |
| Linux AppImage | That one file is replaced |
| Linux `.deb` | It points to the release page, because a package needs root |

The app itself never asks for an administrator password for an update. No scan, flush or administrator removal can run in the app during an install, and no install can start during one of them. Close other open copies of the app first, because the Windows installer ends them. You can cancel while it loads.

A file that cannot be loaded or fails its check changes nothing. If the app cannot be put in place on a Mac and the old one cannot go back either, the app says where the old one is. If the computer goes off in the middle of an install, you may have to install the app again by hand.

## How a download is checked

Tauri's updater puts the file in place only if it carries a signature that was made with this project's update key, for exactly this file and exactly this version. So a changed file is refused, and so is an old version that is passed off as a new one.

**How strong that is.** Somebody who can change a release on GitHub, or the answers of GitHub, cannot make your app install a file of their own. They would also need the private key. It is a secret of this repository that only its release tags can use, so it does not help when somebody has full control of the repository and its workflows.

## The update key, for the maintainer

Only the maintainer makes the key and sees it. It is not in the repository.

1. Make it once: `npx @tauri-apps/cli@2.13.1 signer generate -w ~/.tauri/cleancodeshit-updater.key`, with a long password from a password manager.
2. Keep a copy of the file and the password in the password manager.
3. In the repository, under Settings, Environments, make the environment `desktop-updates`. Under deployment branches and tags, choose selected ones and add one rule for the tag `desktop-v*`. Then add two secrets to this environment: `TAURI_SIGNING_PRIVATE_KEY` with the text of that file, and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`. Do not make them repository secrets, because a workflow on any branch could read those.
4. Put the text of `cleancodeshit-updater.key.pub` into `plugins.updater.pubkey` in `apps/desktop/src-tauri/tauri.conf.json`. That half is public.

From then on the desktop release workflow signs the files for each tag, in a job of its own. It stops when a secret is missing or does not belong to the public key. Copies from before the first version with the key have to be updated by hand once.

If the key or its password is lost, no installed app accepts another update. Everybody has to install one new version, with a new key, by hand. If the private key gets out, the same is needed, and everybody has to be told: installed apps go on trusting the old key until they are replaced by hand.
