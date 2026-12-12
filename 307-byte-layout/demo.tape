Output demo.gif
Set Shell bash
Set FontSize 15
Set Width 1400
Set Height 720
Set TypingSpeed 15ms
Hide
Type "export PS1='$ ' && clear" Enter
Show
Type "cat hello.must" Sleep 200ms Enter
Sleep 2s
Type "# before (#337)" Enter
Type "bin-before/must compile hello.must -o hello.wasm" Sleep 200ms Enter
Sleep 3s
Type "# after (#307)" Enter
Type "bin-after/must compile hello.must -o hello.wasm && node --no-warnings wasi.mjs hello.wasm" Sleep 200ms Enter
Sleep 4s
