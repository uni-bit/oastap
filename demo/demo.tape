# VHS tape script for generating the 15-second README demo GIF.
# Usage: vhs demo/demo.tape

Output demo/demo.gif
Set Shell "bash"
Set FontSize 16
Set Width 1080
Set Height 640
Set Theme "Catppuccin Mocha"
Set TypingSpeed 40ms

Type "# 1. Detect OpenAPI 3.1 contract drift from HAR traffic"
Enter
Sleep 500ms

Type "specwatch verify --spec examples/drift-demo/openapi.yaml examples/drift-demo/drift.har"
Enter
Sleep 3s

Type "# 2. Generate a comment-preserving minimal YAML diff"
Enter
Sleep 500ms

Type "specwatch patch --spec examples/drift-demo/openapi.yaml examples/drift-demo/drift.har"
Enter
Sleep 4s

Type "# 3. Fail CI if spec drift remains (--check)"
Enter
Sleep 500ms

Type "specwatch patch --spec examples/drift-demo/openapi.yaml --check examples/drift-demo/drift.har"
Enter
Sleep 2s
