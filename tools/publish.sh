#!/bin/sh
# Builds rosh on the build machines, collects the results and puts them on
# the download page, with an index.html that lists them.
#
#   tools/publish.sh              build, collect, upload
#   tools/publish.sh --no-build   collect what the machines built last
#   tools/publish.sh --dry-run    everything except the upload; the files
#                                 and the page stay in a directory to look at
#
# What is published:
#   rosh-windows-x64.exe    from the Windows machine
#   rosh-macos-arm64.zip    rosh.app, from the Mac
#   SHA256SUMS, index.html, icon.png
#
# The machines and the destination can be set in the environment:
#   ROSH_MAC          ssh destination of the Mac            (ca@ca-mini)
#   ROSH_MAC_DIR      the build directory there             (_ai/rosh, in the home directory)
#   ROSH_WIN_SSH      command that runs a cmd.exe line on the Windows machine
#                                                           (~/bin/ssh-desktop.sh)
#   ROSH_WIN_SCP      command that copies to and from it; "desktop:" is the
#                     machine                               (~/bin/scp-desktop.sh)
#   ROSH_WIN_DIR      the build directory there             (D:/_ai/rosh)
#   ROSH_DEST         where the downloads go, for rsync
#                     (ca@ca:/opt/containers/caddy/www/ffeineaddiction/dl/rosh/)
#
# Linux is not built: there is no machine set up for it yet.
set -eu

MAC=${ROSH_MAC:-ca@ca-mini}
MAC_DIR=${ROSH_MAC_DIR:-_ai/rosh}
WIN_SSH=${ROSH_WIN_SSH:-$HOME/bin/ssh-desktop.sh}
WIN_SCP=${ROSH_WIN_SCP:-$HOME/bin/scp-desktop.sh}
WIN_DIR=${ROSH_WIN_DIR:-D:/_ai/rosh}
DEST=${ROSH_DEST:-ca@ca:/opt/containers/caddy/www/ffeineaddiction/dl/rosh/}

build=1
upload=1
for arg in "$@"; do
    case $arg in
        --no-build) build=0 ;;
        --dry-run) upload=0 ;;
        -h | --help) sed -n '2,/^set -eu/p' "$0" | sed '$d; s/^# \{0,1\}//'; exit 0 ;;
        *) echo "publish.sh: unknown argument $arg (see --help)" >&2; exit 2 ;;
    esac
done

root=$(cd "$(dirname "$0")/.." && pwd)
version=$(sed -n 's/^version = "\(.*\)"/\1/p' "$root/Cargo.toml" | head -1)
stage=$(mktemp -d "${TMPDIR:-/tmp}/rosh-publish.XXXXXX")
[ "$upload" = 1 ] && trap 'rm -rf "$stage"' EXIT
say() { printf '\n== %s\n' "$*"; }
# The Windows helpers print an ssh notice on every call.
quiet() { grep -v '^\*\*' || true; }
win_dir_backslash=$(printf '%s' "$WIN_DIR" | tr / '\\')

if [ "$build" = 1 ]; then
    say "source to the build machines"
    tar -C "$root" --exclude=./target --exclude=./.git -cf "$stage/source.tar" .
    ssh -o BatchMode=yes "$MAC" "mkdir -p $MAC_DIR && tar -xf - -C $MAC_DIR" < "$stage/source.tar"
    "$WIN_SCP" "$stage/source.tar" "desktop:$WIN_DIR/source.tar" 2>&1 | quiet
    "$WIN_SSH" "cd /d $win_dir_backslash && tar -xf source.tar && del source.tar" 2>&1 | quiet
    rm "$stage/source.tar"

    say "building on the Mac"
    # The login shell there may be anything; the script is for sh.
    ssh -o BatchMode=yes "$MAC" sh -s <<MAC_BUILD
set -eu
cd $MAC_DIR
PATH=\$HOME/.cargo/bin:\$PATH
cargo build --release 2>&1 | grep -E '^(error|warning: unused)|-->|Finished' || true
test target/release/rosh -nt Cargo.toml || { echo "the Mac build failed" >&2; exit 1; }
MAC_BUILD

    say "building on Windows"
    # A target directory of its own: target\release\rosh.exe may be running.
    "$WIN_SSH" "cd /d $win_dir_backslash && cargo build --release --target-dir target-dist 2>&1" 2>&1 \
        | grep -E '^(error|warning: unused)|-->|Finished' || true
fi

say "collecting"
ssh -o BatchMode=yes "$MAC" sh -s <<MAC_PACK
set -eu
cd $MAC_DIR
sh tools/bundle-macos.sh >/dev/null
rm -f target/release/rosh-macos-arm64.zip
# ditto keeps the signature and the permissions; plain zip does not.
ditto -c -k --keepParent target/release/rosh.app target/release/rosh-macos-arm64.zip
MAC_PACK
scp -q -o BatchMode=yes "$MAC:$MAC_DIR/target/release/rosh-macos-arm64.zip" "$stage/"
"$WIN_SCP" "desktop:$WIN_DIR/target-dist/release/rosh.exe" "$stage/rosh-windows-x64.exe" 2>&1 | quiet
for file in rosh-macos-arm64.zip rosh-windows-x64.exe; do
    [ -s "$stage/$file" ] || { echo "publish.sh: $file did not arrive" >&2; exit 1; }
done
cp "$root/assets/icon.png" "$stage/icon.png"
(cd "$stage" && sha256sum rosh-windows-x64.exe rosh-macos-arm64.zip > SHA256SUMS)

say "index.html"
built=$(date -u '+%Y-%m-%d %H:%M UTC')
size() { du -h "$stage/$1" | cut -f1; }
sum() { sed -n "s/  $1\$//p" "$stage/SHA256SUMS"; }
row() { # file, platform, what it is
    cat <<ROW
      <tr>
        <td><a class="file" href="$1" download>$1</a><div class="what">$3</div></td>
        <td>$2</td>
        <td>$(size "$1")</td>
        <td><code>$(sum "$1")</code></td>
      </tr>
ROW
}
cat > "$stage/index.html" <<HTML
<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>rosh downloads</title>
<link rel="icon" href="icon.png">
<style>
  :root { color-scheme: dark; }
  body { margin: 0; background: #12151b; color: #c9c7cd; font: 16px/1.5 system-ui, sans-serif; }
  main { max-width: 860px; margin: 0 auto; padding: 48px 24px; }
  header { display: flex; align-items: center; gap: 20px; margin-bottom: 8px; }
  header img { width: 72px; height: 72px; }
  h1 { margin: 0; font-size: 32px; color: #e6e9ef; }
  h2 { margin: 40px 0 8px; font-size: 18px; color: #e6e9ef; }
  .sub { margin: 0; color: #8a8d96; }
  table { width: 100%; border-collapse: collapse; margin-top: 28px; }
  th { text-align: left; font-weight: 600; color: #8a8d96; font-size: 13px; padding: 8px 12px; border-bottom: 1px solid #3a4152; }
  td { padding: 14px 12px; border-bottom: 1px solid #23272e; vertical-align: top; }
  a { color: #f0c674; }
  a.file { font-weight: 600; text-decoration: none; }
  a.file:hover { text-decoration: underline; }
  .what { color: #8a8d96; font-size: 14px; }
  code, pre { font: 13px ui-monospace, Consolas, Menlo, monospace; }
  td code { color: #8a8d96; word-break: break-all; }
  pre { background: #1e2127; border: 1px solid #23272e; border-radius: 6px; padding: 12px 14px; overflow-x: auto; color: #e6e9ef; }
  li { margin: 6px 0; }
</style>
</head>
<body>
<main>
  <header>
    <img src="icon.png" alt="">
    <div>
      <h1>rosh</h1>
      <p class="sub">A terminal for Windows, macOS and Linux. Version $version, built $built.</p>
    </div>
  </header>

  <table>
    <thead><tr><th>Download</th><th>Platform</th><th>Size</th><th>SHA-256</th></tr></thead>
    <tbody>
$(row rosh-windows-x64.exe "Windows 10 and 11, 64-bit" "One file. Put it anywhere and run it.")
$(row rosh-macos-arm64.zip "macOS 11 or later, Apple silicon" "rosh.app. Unzip it and move it to Applications.")
    </tbody>
  </table>
  <p class="sub">The same sums as a file: <a href="SHA256SUMS">SHA256SUMS</a>.</p>

  <h2>The first start</h2>
  <p>These builds are not signed with a paid developer certificate, so the system asks before it runs them.</p>
  <ul>
    <li><b>Windows:</b> SmartScreen may say "Windows protected your PC". Choose <i>More info</i>, then <i>Run anyway</i>.</li>
    <li><b>macOS:</b> a downloaded app is quarantined, and macOS may call it damaged or refuse to open it.
      Take the quarantine off once, then open it as usual:
      <pre>xattr -dr com.apple.quarantine /Applications/rosh.app</pre></li>
  </ul>

  <h2>Using it</h2>
  <ul>
    <li>Tabs: Ctrl+Shift+T opens one, Ctrl+Shift+W closes it, Ctrl+Tab goes to the next.</li>
    <li>Select text with the mouse to copy it. Ctrl+V, Ctrl+Shift+V or the right mouse button paste.</li>
    <li>File &gt; Settings opens <code>settings.json</code>. File &gt; Start Recording records the tab as an asciicast.</li>
    <li><code>rosh FILE.cast</code> plays a recording.</li>
  </ul>
</main>
</body>
</html>
HTML

if [ "$upload" = 0 ]; then
    say "dry run: nothing uploaded"
    ls -l "$stage"
    echo "the files are in $stage"
    exit 0
fi

say "uploading to $DEST"
# No --delete: the folder may hold things this script did not put there.
rsync -t --chmod=F644 "$stage"/rosh-windows-x64.exe "$stage"/rosh-macos-arm64.zip "$stage"/SHA256SUMS \
    "$stage"/icon.png "$stage"/index.html "$DEST"
echo "published rosh $version ($built)"
