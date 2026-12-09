# Source and crate release checks

Run these checks **before** publishing. None of these commands publish a crate, tag a commit, or create a GitHub release.

1. Start with a clean checkout of the candidate revision. From the workspace root, run `cargo test --workspace --locked`.
2. Install from source into a fresh directory rather than overwriting an existing binary. The following is a Windows PowerShell example:

   ```powershell
   $root = Join-Path ([IO.Path]::GetTempPath()) ("specwatch-install-" + [guid]::NewGuid())
   cargo install --locked --path crates/specwatch --root $root
   if ($LASTEXITCODE -ne 0) { throw "Install failed" }
   $exe = Join-Path $root "bin/specwatch.exe"
   & $exe --version
   if ($LASTEXITCODE -ne 0) { throw "Version check failed" }
   & $exe verify --spec tests/fixtures/petstore-3.1.yaml tests/fixtures/valid.har
   if ($LASTEXITCODE -ne 0) { throw "Expected a clean capture" }
   & $exe verify --spec examples/drift-demo/openapi.yaml examples/drift-demo/drift.har
   if ($LASTEXITCODE -ne 1) { throw "Expected contract drift" }
   ```

3. Package **both** crates together so Cargo verifies the CLI against the staged core crate, not a previously published version. Use the current stable Cargo for the multi-package verification; test the minimum Rust version separately. With Python 3.11+:

   ```console
   cargo package --locked -p specwatch-core -p specwatch
   python scripts/check-crate-archives.py target/package
   ```

   If you set `CARGO_TARGET_DIR`, pass its `package` subdirectory instead. Each archive must contain the root README and both license texts. Update the package-local license copies when the workspace license changes.

4. Verify the consumer workflow can fetch the exact reviewed commit using the intended runner credentials. Do not give repository credentials to untrusted pull requests. Source and Cargo checks do **not** exercise the release installers or establish that an executable is signed. Test each intended binary on its native platform and check signatures before announcing binary distribution.