# Code signing

diskmate's releases are not code-signed yet, so Windows SmartScreen warns on
first run. The plan is to apply to [SignPath Foundation](https://signpath.org),
which gives open-source projects a free code signing certificate and a free
SignPath.io subscription. This page collects what the application needs and
what has to change in the repository once it is accepted. Nothing here is
wired into the build yet.

Fields marked `TODO(maintainer)` must be filled in by a maintainer before
applying.

## Application material

Apply at <https://signpath.org/apply>. The form is loaded in the browser;
check its current fields there. The answers below cover what SignPath
Foundation's conditions ([terms](https://signpath.org/terms)) ask about.

| Item | Answer |
| --- | --- |
| Project name | diskmate |
| Repository | <https://github.com/GIS-Labs/diskmate> |
| Home and download page | The repository README and <https://github.com/GIS-Labs/diskmate/releases> |
| License | MIT OR Apache-2.0, for all code in the repository (both OSI-approved, no commercial dual licensing) |
| Proprietary components | None. Dependencies are open-source Rust crates listed in `Cargo.lock`; the program links only Windows system libraries |
| What it does | Explains what takes up space on the Windows C: drive and whether it is safe to remove; cleans up, moves folders to another drive and undoes its own actions. Described in the README |
| Released | Yes, v0.1.0 (portable zip). The installer ships from v0.2.0 |
| Maintained | Yes, active development on `main` |
| Files to sign | `diskmate.exe`, the elevated helper `diskmate-helper.exe` (from v0.2) and the installer `diskmate-vX.Y.Z-setup.exe` |
| Build | GitHub Actions on GitHub-hosted Windows runners: `.github/workflows/release.yml` builds with `cargo build --release --locked` and packs the installer with Inno Setup (`installer/diskmate.iss`) when a `v*` tag is pushed |
| Network access | None. diskmate sends no data anywhere |
| Changes to the system | Only what the user confirms in the program: deleting files, moving folders and running Windows' own cleanup commands. Each item explains the effect before anything is done |
| Uninstall | The installer registers an uninstaller in "Apps and features"; the portable zip is removed by deleting its folder |
| Maintainer name | `TODO(maintainer)` |
| Maintainer email | `TODO(maintainer)` |
| Organization | GIS-Labs (`TODO(maintainer)`: legal name or "individual", as the form asks) |
| Committers and reviewers | `TODO(maintainer)`: GitHub accounts with write access |
| Approvers | `TODO(maintainer)`: who approves each signing request |

## Conditions to meet before applying

- **Multi-factor authentication** on GitHub for every member of the
  GitHub organization with write access, and later on SignPath.io.
- **Roles.** SignPath requires authors (trusted committers), reviewers (every
  change from someone else is reviewed) and approvers (each signing request
  is approved by hand). Fill in the table above and publish it in the README
  (see below).
- **Only our own code is signed.** diskmate's binaries are built from this
  repository only, which fits.

## What changes in the repository after acceptance

1. **README section "Code signing policy"**, in both languages, linked from
   the download section. It must contain, word for word:

   > Free code signing provided by [SignPath.io](https://about.signpath.io),
   > certificate by [SignPath Foundation](https://signpath.org)

   plus the team roles, for example "Committers and reviewers: members of
   GIS-Labs with write access" and "Approvers: `TODO(maintainer)`".
2. **Privacy statement** in the same section:

   > This program will not transfer any information to other networked
   > systems unless specifically requested by the user or the person
   > installing or operating it.

3. **File metadata.** SignPath checks the product name and version in the
   signed files. `diskmate.exe` has no version resource yet; add one (for
   example with the `winresource` build dependency) so the product name is
   "diskmate" and the version is the crate version. The installer already
   sets them (`VersionInfoVersion` in `installer/diskmate.iss`).
4. **Signing step in `release.yml`.** Upload the unsigned files to SignPath
   with its GitHub action, wait for the approver, download the signed files,
   then build the zip and the installer from the signed exe files and sign
   the installer too. The SignPath project, its artifact configuration and
   the API token (as a repository secret) are set up at that point.

## Steps for the maintainer

1. Turn on MFA on GitHub for everyone with write access to GIS-Labs/diskmate.
2. Fill in the `TODO(maintainer)` fields above.
3. Submit the form at <https://signpath.org/apply> with the answers in the
   table.
4. When SignPath Foundation accepts the project, open a task to do the
   repository changes listed above.
