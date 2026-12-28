# Updates

What Enrico has to do once (nothing of it is done yet; until then the browser has no updater):

1. In the Apple developer account make a certificate "Developer ID Application" and put it in the keychain of the Mac that builds.
2. Store the login for the notary there: `xcrun notarytool store-credentials leanium`.
3. Make the key for the list, on a volume that is only connected for releases: `leanium-sign --new-key /Volumes/OFFLINE/leanium.key`. It prints the public half. Keep a second copy of the file elsewhere: without it no installed browser takes an update any more.
4. Choose an https address for the list that will stay, such as `https://HOST/leanium/updates.list`.
5. Build every release with `LEANIUM_UPDATE_ADDRESS` (4), `LEANIUM_UPDATE_KEY` (the public half) and `LEANIUM_UPDATE_TEAM` (the ten characters of the team) set.

For each release:

0. `tools/check-updater` has to pass: it is the only build with an address, a key and a team before the real one.

6. Raise the version in `Cargo.toml`, build, `tools/make-app OUT`, then sign the helpers (`Contents/Helpers/leanium-decode`, `Contents/Helpers/leanium-call` and `Contents/Helpers/leanium-translate`, the others in `Contents/MacOS`) and the app last, all with the same Developer ID, using `codesign --force --options runtime --timestamp --sign "Developer ID Application: …"` (V8 needs the entitlement `com.apple.security.cs.allow-jit` where scripts are compiled, and the app itself needs `com.apple.security.device.camera` and `com.apple.security.device.audio-input` for calls), `ditto -c -k --keepParent`, `xcrun notarytool submit --wait --keychain-profile leanium`, `xcrun stapler staple`.
7. `tools/make-update OUT/Leanium.app --address https://HOST/leanium/ --dry-run`, then with `--out DIR --key /Volumes/OFFLINE/leanium.key`.
8. Upload the archives first and `updates.list` last. A version that is out is never changed; a bad one is taken out of the list at once (whoever has it waiting for the next start drops it with the next look) and followed by a higher one.
9. Without a release, make and upload a new list before 90 days are over (step 7 again with the same app and `DIR`; the archive comes out the same). An old list counts for nothing, so that nobody can hold a version back.
10. Try the first update with a copy of the app in a folder of your own and a list on a server of your own before anybody else gets it.

## Rules for every version

A new version that does not run well goes back to the one before, after it may have written to the profile. So:

* What a version writes into the profile, the version before it must be able to read without losing anything: new lines or fields that the old one passes over, never another first line or another meaning. A format is changed in two releases: the first one reads both, the next one writes the new one.
* The same holds for `step` and `refused` beside the app: the guard is a program of the old version and reads what the new one writes.
* Whoever changes a format adds a file of the last release to its test, as `the_version_before_can_read_it` in `lean_window/src/updates.rs` has it.
