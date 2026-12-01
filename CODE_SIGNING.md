# Windows Code-Signing Policy

## v2.5.1 release status

The Windows MSI, Setup.exe, and portable executable distributed with v2.5.1 are unsigned.

- They do not carry an Authenticode signature.
- Windows cannot use a verified publisher identity from these files.
- No SignPath signing or certificate-backed publisher identity is claimed for this release.

Windows may display an unknown-publisher or reputation warning. This document does not ask users to disable Windows security protections or treat a warning as proof that a file is safe.

## Verify downloaded packages

The GitHub release includes `SHA256SUMS.txt`. From PowerShell, calculate a downloaded package hash with:

```powershell
Get-FileHash .\BitChord-PC-CommandZtain-v2.5.1-win64.msi -Algorithm SHA256
```

Compare the resulting SHA-256 value with the corresponding entry in `SHA256SUMS.txt` obtained from the project release page.

A matching checksum confirms that the file matches the published checksum value. It does not independently establish the publisher identity or guarantee that software is harmless.

## Future releases

If a future release is digitally signed, its release documentation will identify the signing status and publisher certificate details. Do not assume that a future or previous build is signed based on this policy.
