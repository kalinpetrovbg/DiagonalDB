# Sign a Windows release

[Installation](installation.md) · [Release script](../scripts/release.py) · [Tests](../scripts/test_release.py)

The published Windows binaries in [v1.0.0](https://github.com/kalinpetrovbg/DiagonalDB/releases/tag/v1.0.0)
are unsigned. This guide covers preparing a future release. Keep published
archives and checksums intact. A signature identifies the publisher.
Each machine's application control policy still decides what may run.

## Check the signing host

Use a trusted Windows x64 build host with Python 3.11+, Windows PowerShell,
the Windows SDK, Git, Rust with the MSVC target, Node.js 20+ and Docker
for Linux containers. The [packaging script](../scripts/release.py) runs
the Linux checks first and needs its base images available.

Choose a code signing certificate issued to the publisher. Its private key
must be accessible to the signing account through the Windows certificate
store and key provider. Keep the key with that provider. The script accepts
a public certificate thumbprint and uses no key files or passwords.

```powershell
Get-ChildItem -Path Cert:\CurrentUser\My -CodeSigningCert |
    Select-Object Subject, Thumbprint, NotAfter, HasPrivateKey
Get-ChildItem -Path "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\signtool.exe" |
    Select-Object FullName
```

For a machine certificate, use `Cert:\LocalMachine\My` and change
`CurrentUser` to `LocalMachine` below. Supply the certificate provider's
RFC 3161 service URL without credentials. Run from the repository root.

```powershell
$signing = @(
    '--signtool', (Read-Host 'Absolute path to the SDK signtool.exe')
    '--windows-store', 'CurrentUser'
    '--windows-cert', (Read-Host '40 hexadecimal digits of the certificate thumbprint')
    '--timestamp-url', (Read-Host 'RFC 3161 service URL')
)
python -B scripts/release.py --check-signing @signing
if ($LASTEXITCODE -ne 0) { throw 'Signing configuration check failed' }
```

This checks the tool path, certificate dates, purpose and private key
association. It does not sign a file, contact the timestamp service or
prove that the provider will authorize a signature.

## Package and verify

Check the commit, workspace and agent versions, and installation guide
before packaging. The script reads source files from Git HEAD. Run the
tests and choose a new output directory.

```powershell
python -B -m unittest discover -s scripts
if ($LASTEXITCODE -ne 0) { throw 'Release tests failed' }
python -B scripts/release.py target/signed-candidate @signing
if ($LASTEXITCODE -ne 0) { throw 'Packaging failed' }
```

1. [SignTool](https://learn.microsoft.com/en-us/windows/win32/seccrypto/signtool)
   selects the certificate by thumbprint. Both `diagonal-server.exe` and
   `diagonaldb-mcp.exe` use SHA-256 for the file and RFC 3161 timestamp digests.
2. After extracting the candidate ZIP, SignTool checks every signature
   under the Authenticode policy. Warnings fail the build.
   [Get-AuthenticodeSignature](https://learn.microsoft.com/en-us/powershell/module/microsoft.powershell.security/get-authenticodesignature)
   checks the signing certificate against the chosen thumbprint and
   confirms a timestamp on both files before either runs.
3. Version checks, key generation, the five-agent recovery example and
   the two-process adapter test must pass. The script then writes the
   tested archives and their SHA-256 hashes to the destination.

Omitting all signing options keeps the unsigned local build available.
Supplying only part of the configuration stops the build. The script
does not publish files. Before publishing, verify a downloaded candidate
on a separate Windows host under the target application control policy.
Record the publisher and certificate thumbprint with the release notes.
