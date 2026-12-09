# ConPTY

`conpty.dll` and `OpenConsole.exe` are Microsoft's console host for
terminals, from the NuGet package
[Microsoft.Windows.Console.ConPTY](https://www.nuget.org/packages/Microsoft.Windows.Console.ConPTY)
version 1.25.261109001 (x64), built from
[microsoft/terminal](https://github.com/microsoft/terminal). They are under
the MIT licence (see `LICENSE`) and are signed by Microsoft.

rosh carries them inside `rosh.exe` and uses them instead of the ConPTY
that is part of Windows (see `src/conpty.rs` for why and how).

| file | bytes | SHA-256 |
|---|---|---|
| `conpty.dll` | 119608 | `e971856f89748dc3b458125e9afdd79b5e9574a7c937676116d3cbbd3b71f492` |
| `OpenConsole.exe` | 1089336 | `b17e48b07ef153b420f0a6e178bacd31fb4c3390e21ae746586213fc0719a775` |

To update: download a newer package, take `runtimes/win-x64/native/conpty.dll`
and `build/native/runtimes/x64/OpenConsole.exe` from it (a `.nupkg` is a
zip), and change the version in `src/conpty.rs` and here.
