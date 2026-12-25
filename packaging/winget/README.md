# winget manifest

Template for publishing RustToys to the [Windows Package Manager](https://learn.microsoft.com/windows/package-manager/)
community repository, [microsoft/winget-pkgs](https://github.com/microsoft/winget-pkgs).
It uses the three-file layout (version, installer, default locale) of manifest schema 1.10
and installs `rusttoys.exe` as a **portable** package, so `winget install samu-mi8.RustToys`
puts it on `PATH` as the `rusttoys` command.

| File | Contents |
|---|---|
| `samu-mi8.RustToys.yaml` | version manifest |
| `samu-mi8.RustToys.installer.yaml` | download URL, SHA256, portable install |
| `samu-mi8.RustToys.locale.en-US.yaml` | name, publisher, license, description |

## Placeholders

| Placeholder | Value |
|---|---|
| `{{VERSION}}` | version without the `v`, e.g. `0.6.0` (must match the release tag `v0.6.0`) |
| `{{SHA256}}` | SHA256 of `rusttoys.exe`, from the release notes or `SHA256SUMS.txt` |
| `{{RELEASE_DATE}}` | release date, `YYYY-MM-DD` |
| `{{LICENSE}}` | SPDX identifier of the repository license, e.g. `MIT` |

The repository has no `LICENSE` file yet. winget requires the `License` field, so choose a
license and add the file before the first submission.

## Submitting

1. Push a tag `vX.Y.Z` matching `Cargo.toml`; the `Release` workflow builds the exe and
   publishes the GitHub Release with its SHA256.
2. Fill the placeholders in the three files (in a copy outside this folder, or directly
   with `wingetcreate`), then validate locally:

   ```powershell
   winget validate --manifest <folder>
   winget install --manifest <folder>   # needs LocalManifestFiles enabled: winget settings --enable LocalManifestFiles
   ```

3. Submit with [wingetcreate](https://github.com/microsoft/winget-create)
   (`winget install Microsoft.WingetCreate`), which forks winget-pkgs and opens the PR:

   ```powershell
   wingetcreate submit --token <github-token> <folder>
   ```

### Later versions

Once the package exists in winget-pkgs, a new version needs only the new URL;
`wingetcreate` downloads the exe and computes the hash itself:

```powershell
wingetcreate update samu-mi8.RustToys --version X.Y.Z `
  --urls https://github.com/samu-mi8/rusttoys/releases/download/vX.Y.Z/rusttoys.exe `
  --submit --token <github-token>
```
