Clean Code Shit @VERSION@ (Windows preview)
============================================

This ZIP holds cleancodeshit.exe, the command line cleaner for Windows. The
preview is unsigned. macOS and Linux keep the Bash cleaner.

1. Check the download first
---------------------------
Compare the ZIP's SHA-256 with its line in SHA256SUMS on the release page:

    (Get-FileHash .\cleancodeshit-@VERSION@-windows-<arch>.zip -Algorithm SHA256).Hash

Optional provenance check, with the GitHub CLI:

    gh attestation verify .\cleancodeshit-@VERSION@-windows-<arch>.zip --repo bankerneel/cleancodeshit

2. If Windows blocks it
-----------------------
A ZIP downloaded in a browser carries an internet-zone mark. After the checksum
matches, run Unblock-File on the ZIP before you extract it, or choose
"More info" then "Run anyway" in the SmartScreen prompt. Never do either before
the checksum matches.

3. Use it
---------
    .\cleancodeshit.exe --help
    .\cleancodeshit.exe --list            show what is using space; changes nothing
    .\cleancodeshit.exe --dry-run         walk through a cleanup; changes nothing
    .\cleancodeshit.exe                   scan, choose, confirm, clean, report

It runs as your normal user and refuses to run as administrator. It never asks
for administrator rights. Entries Windows denies access to are reported as
needing admin and left in place.

To install it for your user, with an optional ccsh short name, use install.ps1
from the same release page. It keeps one record of exactly what it created. To
remove it again, run install.ps1 -Uninstall: it removes only the files in that
record that have not changed, the one PATH entry it added, and folders it
created that are now empty. Anything it cannot remove yet stays in the record,
so running it again finishes the job. Add -RemoveLogs to also remove the run
logs this install wrote (their first line carries the install id); other files
in the log folder are listed and left.

The installer and the program refuse a folder that another local account can
change. If that account is yours, for example the group a coding agent sandbox
runs under, trust it with -TrustAccount NAME (installer), --trust-account NAME
(program) or the user environment variable CLEANCODESHIT_TRUSTED_ACCOUNTS
(names or SIDs separated by semicolons). Broad groups and domain accounts are
refused.

Created by Neel Banker, based on real-life usage.
https://cleancodeshit.app/
