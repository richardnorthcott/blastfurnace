# Blastfurnace in your editor

Apps such as Smithy open code in the editor or IDE you choose, at
the line in question where the editor allows it. To send code the other way,
every add-on here calls the `blastfurnace` command:

    blastfurnace share file=src/main.rs start=40 end=72 post=p_…
    blastfurnace share text="$SELECTION" name=main.rs          # to the last thread you shared to
    blastfurnace share file=notes.sql space=s_… title="Slow query"   # a new post

`blastfurnace` is the command-line client (`cargo install --path crates/blastfurnace-cli`,
or copy `target/release/blastfurnace` onto your PATH) and signs in once with
`blastfurnace sign_in server=… handle=…`. It posts the code fenced with its
language, so apps can colour it.

| Editor | Opens at the line | Sends code back |
|---|---|---|
| BBEdit | yes (`x-bbedit://`) | `bbedit/` scripts: copy into BBEdit ▸ Scripts |
| VS Code, Cursor, Windsurf, VSCodium | yes | `vscode/` extension: `code --install-extension` the folder, or symlink it into `~/.vscode/extensions` |
| JetBrains IDEs (IntelliJ, PhpStorm, WebStorm, PyCharm, RustRover, CLion, GoLand, Android Studio) | yes | `jetbrains/Blastfurnace.xml`: copy into the IDE's `tools` settings folder |
| Sublime Text | yes | `sublime/Blastfurnace.sublime-build` |
| Zed | yes | `zed/tasks.json`: merge into your Zed tasks |
| Nova, TextMate | yes | call `blastfurnace share` from a task or command |
| Xcode | opens the file | from Terminal: `blastfurnace share file=…` (a Source Editor Extension is planned) |

Code colouring in apps comes from language modules in BBEdit's codeless
language module format (apps such as Smithy ship them).
