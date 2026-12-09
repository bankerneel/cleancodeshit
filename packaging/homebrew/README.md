# Publish the Homebrew tap

The tap is live at [bankerneel/homebrew-tap](https://github.com/bankerneel/homebrew-tap) and serves `Formula/cleancodeshit.rb`. Its CI installs, tests and uninstalls the formula on macOS. The tag workflow updates the formula if `HOMEBREW_TAP_TOKEN` is configured. Otherwise, update it manually after the release is published.

1. Follow the [release steps](../../CONTRIBUTING.md#releasing) to update the template and publish the GitHub release.
2. Download the tag archive specified in [the formula template](cleancodeshit.rb.in) and compute its SHA-256 with `shasum -a 256` or `sha256sum`. The archive and the standalone script have different checksums.
3. In `bankerneel/homebrew-tap`, copy the template to `Formula/cleancodeshit.rb`, replace `@TARBALL_SHA256@` with the tag archive checksum, and push the formula update.
4. Install and test the formula with `brew install bankerneel/tap/cleancodeshit` and `brew test bankerneel/tap/cleancodeshit`.

From this template onward, the formula installs `cleancodeshit` and a `ccsh` link to it, and its test runs `--version` through both names. Users can uninstall the formula with `brew uninstall cleancodeshit`. To remove the tap too, run `brew untap bankerneel/tap`.

## The bottle

The formula is a Bash script plus a `ccsh` link, so it is architecture independent and ships one `all` bottle. The template carries no bottle block. For a stable tag, the release workflow adds the block to the tap copy after the tap formula update: a macOS job installs the formula with `brew install --build-bottle`, creates the bottle with `brew bottle --json --root-url` pointing at the release, retags the bottle file to `all` with `brew bottle --merge --write --no-commit`, uploads the bottle as a release asset under both the local double-hyphen filename `cleancodeshit--X.Y.Z.all.bottle.tar.gz` and the single-hyphen download name `cleancodeshit-X.Y.Z.all.bottle.tar.gz` that brew builds from the root_url, and pushes the updated formula to the tap. It then reinstalls from the tap and checks that the install pours the bottle and that `cleancodeshit --version` and `ccsh --version` work. Pouring a bottle needs no compiler and no Xcode Command Line Tools.

To prove the bottle steps without a tag, run the release workflow manually with the `dry_run` input left true. The dry run uses the formula currently in the tap, writes the bottle into a scratch folder, and verifies the pour from there. It uploads nothing and pushes nothing.

If you update the tap by hand (step 3 above), add the same bottle block after the release asset exists, with the asset SHA-256 as the `all` checksum, or users will get a source install and Homebrew will ask for the Command Line Tools.
