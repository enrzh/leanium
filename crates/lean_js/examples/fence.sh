#!/bin/sh
# Makes signed copies of the example `fence` and runs it with them:
#   crates/lean_js/examples/fence.sh <program> [options of `fence run`]
#
# The signatures are ad hoc: no certificate and no keychain. All files go into a
# new folder for each run, and nothing is deleted. Outside of it are only the
# containers that macOS makes for the App Sandbox; they are listed at the end.
# Their names have a part from the program's checksum: macOS ties a container to
# the signature, and could refuse it to another build, or ask the user.
set -eu

program=$1
shift
base=/Volumes/Predator/Caches/tmp/leanium/fence
mkdir -p "$base"
dir=$(mktemp -d "$base/run.XXXX")
echo "in $dir"
# For this shell too, which keeps the texts below in files for a moment.
mkdir "$dir/tmp"
export TMPDIR="$dir/tmp/"
id=org.leanium.fence.b$(shasum -a 256 "$program" | cut -c1-12)

entitlements() { # file, keys...
    file=$1
    shift
    {
        echo '<?xml version="1.0" encoding="UTF-8"?>'
        echo '<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">'
        echo '<plist version="1.0"><dict>'
        for key; do echo "<key>$key</key><true/>"; done
        echo '</dict></plist>'
    } >"$file"
}

bundle() { # folder, name, type, more
    mkdir -p "$1/Contents/MacOS"
    cp "$program" "$1/Contents/MacOS/fence"
    cat >"$1/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>$2</string>
<key>CFBundleExecutable</key><string>fence</string>
<key>CFBundleName</key><string>fence</string>
<key>CFBundlePackageType</key><string>$3</string>
<key>CFBundleVersion</key><string>1</string>
<key>CFBundleShortVersionString</key><string>1</string>
<key>LSUIElement</key><true/>
$4
</dict></plist>
PLIST
}

jit=com.apple.security.cs.allow-jit
entitlements "$dir/hard.plist" $jit
entitlements "$dir/app.plist" com.apple.security.app-sandbox $jit

# The hardened runtime alone, and with a fence of our own.
cp "$program" "$dir/hard"
codesign --force --sign - --options runtime --entitlements "$dir/hard.plist" "$dir/hard"

# The App Sandbox, for a program that is started like any other.
bundle "$dir/Page.app" $id.page APPL ''
codesign --force --sign - --options runtime --entitlements "$dir/app.plist" "$dir/Page.app"

# The same as an XPC service of a program without a sandbox.
service=$id.service
bundle "$dir/Fence.app" $id APPL ''
bundle "$dir/Fence.app/Contents/XPCServices/$service.xpc" $service 'XPC!' '<key>XPCService</key><dict>
<key>ServiceType</key><string>Application</string>
<key>EnvironmentVariables</key><dict><key>MallocSpaceEfficient</key><string>1</string></dict>
</dict>'
codesign --force --sign - --options runtime --entitlements "$dir/app.plist" "$dir/Fence.app/Contents/XPCServices/$service.xpc"
codesign --force --sign - "$dir/Fence.app"

mkdir "$dir/files"
# Of the program, not of `tee`: 0 is good, 1 shows a missing fence or nothing at
# all, 2 has a kind that does not work.
set -o pipefail
code=0
"$dir/Fence.app/Contents/MacOS/fence" run --dir "$dir/files" --regions \
    --exe "hard=hardened=$dir/hard" \
    --exe "hard+own=own=$dir/hard" \
    --exe "app=app=$dir/Page.app/Contents/MacOS/fence" \
    --service $service "$@" 2>&1 | tee "$dir/report.txt" || code=$?

{
    echo
    echo "made by macOS outside of the folder, and left there:"
    for place in Containers "Application Scripts"; do
        for name in $id $id.page $service; do
            if [ -e "$HOME/Library/$place/$name" ]; then echo "  ~/Library/$place/$name"; fi
        done
    done
} | tee -a "$dir/report.txt"
exit $code
