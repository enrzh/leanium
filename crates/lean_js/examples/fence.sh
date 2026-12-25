#!/bin/sh
# Makes signed copies of the example `fence` and runs it with them:
#   crates/lean_js/examples/fence.sh <program> [options of `fence run`]
#
# The signatures are ad hoc: no certificate and no keychain. Nothing is deleted:
# each run has a new folder below $FENCE_DIR. The copies for the App Sandbox
# make macOS create ~/Library/Containers/org.leanium.fence.*, as for any app.
set -eu

program=$1
shift
base=${FENCE_DIR:-/Volumes/Predator/Caches/tmp/leanium/fence}
mkdir -p "$base"
dir=$(mktemp -d "$base/run.XXXX")
echo "in $dir"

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
bundle "$dir/Page.app" org.leanium.fence.page APPL ''
codesign --force --sign - --options runtime --entitlements "$dir/app.plist" "$dir/Page.app"

# The same as an XPC service of a program without a sandbox.
service=org.leanium.fence.service
bundle "$dir/Fence.app" org.leanium.fence APPL ''
bundle "$dir/Fence.app/Contents/XPCServices/$service.xpc" $service 'XPC!' '<key>XPCService</key><dict>
<key>ServiceType</key><string>Application</string>
<key>EnvironmentVariables</key><dict><key>MallocSpaceEfficient</key><string>1</string></dict>
</dict>'
codesign --force --sign - --options runtime --entitlements "$dir/app.plist" "$dir/Fence.app/Contents/XPCServices/$service.xpc"
codesign --force --sign - "$dir/Fence.app"

mkdir "$dir/files"
"$dir/Fence.app/Contents/MacOS/fence" run --dir "$dir/files" --regions \
    --exe "hard=none=$dir/hard" \
    --exe "hard+own=own=$dir/hard" \
    --exe "app=app=$dir/Page.app/Contents/MacOS/fence" \
    --service $service "$@" 2>&1 | tee "$dir/report.txt"
