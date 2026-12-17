# Windows Code Signing, Smart App Control, and Binary Verification

## Why Windows Smart App Control / SmartScreen Prompts on Unsigned `.exe` Builds
Windows 11 **Smart App Control** and **Microsoft Defender SmartScreen** block or warn on downloaded `.exe` executables that lack a valid **Authenticode** digital signature from a trusted Certificate Authority (or lack established Microsoft cloud reputation).

> **Security Policy:** Nihility will **never** instruct users to turn off, bypass, or disable Windows Smart App Control or SmartScreen. Disabling Smart App Control permanently lowers OS-wide protection against unsigned malware across your entire Windows 11 installation (and re-enabling it requires a Windows reset).

---

## Free Open-Source Authenticode Signing Roadmap (SignPath Foundation)
Because Nihility is an **MIT open-source** project (`xyanncat/Nihility`), it qualifies for **free Authenticode code signing** through the [SignPath Foundation](https://signpath.org/projects/) for GitHub Actions releases:

1. **Automated Workflow Ready:** [.github/workflows/signpath-sign.yml](.github/workflows/signpath-sign.yml) submits built Windows release artifacts (`nihility-windows-x86_64.exe`, `nihility-windows-x86_64-h264.exe`, `nihility-installer-windows-x86_64.exe`) from immutable CI runs, verifies signatures, recomputes `SHA256SUMS.txt`, and re-uploads signed executables to the GitHub Release.
2. **Maintainer Setup Steps (`@xyanncat`):**
   - Apply at SignPath Foundation linking `https://github.com/xyanncat/Nihility` (MIT license, reproducible CI builds from `main` / version tags).
   - Install the SignPath GitHub App on `xyanncat/Nihility`.
   - Set repository secrets & variables:
     - Secret: `SIGNPATH_API_TOKEN`
     - Variables: `SIGNPATH_ORGANIZATION_ID`, `SIGNPATH_PROJECT_SLUG`, `SIGNPATH_SIGNING_POLICY_SLUG`
   - Future tags (`v*`) or `workflow_dispatch` runs of **Sign Windows Release (SignPath)** will then publish Authenticode-signed Windows binaries trusted out of the box by Smart App Control & SmartScreen.

---

## Safe Verification Options Today (Without Lowering Windows Security)
1. **Verify SHA-256 Integrity:** Every release ships signed hashes via GitHub HTTPS in `SHA256SUMS.txt`.
2. **Build Locally From Audited Source (Always Clean):**
   ```powershell
   git clone https://github.com/xyanncat/Nihility.git
   cd Nihility
   cargo build --release
   ```
3. **Package Manager Distribution:** WinGet manifest templates live in [packaging/winget/](packaging/winget/).
