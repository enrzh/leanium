# Leanium mit Rune – Migrationsliste

Ausgangspunkt ist der Plattformstand `0014d370`. Der reguläre Browser bleibt Standard.
Die Probe verwendet dieselben Quellen für Bibliothek, Fenster und Helfer. Sie hat einen
eigenen Cargo-Workspace. Die optionalen Abhängigkeiten `rune`, `rune-kit` und `rune-core`
stammen aus [anomalyco/rune](https://github.com/anomalyco/rune) bei
`8aff10c78deeaf4ed558d179a70cfb9a8c8eb007`. Kein zusätzlicher App-Start, Profildienst
oder Zugriff auf Webinhalte. Das Manifest muss bei Änderungen am Fensterpaket mitgepflegt werden.

## Bau und Nachweis

Der Prüfhelfer `pruefe` baut offline mit dem lokalen V8-Archiv und dem Zielordner
`target/rune-probe`. Er führt `cargo test --offline --manifest-path crates/lean_window/rune-probe/Cargo.toml -p lean_window --lib`
aus. Dabei ist `rune-ui` aktiv. Der reguläre Workspace verwendet in Bibliothekstests
nur `rune-core`. Die Patches für `parley_engine`, `winit`, `sctk-adwaita`, `wgpu-hal`
und `naga` bleiben im isolierten Workspace, ebenso die beiden Leanium-Patches.
Das native Binärziel, die Paketgröße und die Lizenzprüfung bleiben offen.

### Messungen vom 29. Dezember 2026

* Lauf 4 hatte 439 bestandene Tests und sechs Fehler. Beim Wechsel auf privat
  enthielt der Zustand schon den neuen Wert, die CPU-Aufnahme noch
  `0xffececec` statt `0xff3e2b5c`. Der Zwischenablagetest las und verglich
  unterschiedliche Manifeste. Beide Prüfungen bestanden ab Lauf 5 einschließlich
  der vollständigen Dateibytes und der ursprünglichen Schlüsselbedingung. Der
  einmalige Fehler im lokalen Service-Worker-Test trat in Lauf 5 und 6 ohne
  Änderung an diesem Test oder der Service-Implementierung nicht wieder auf.
* Lauf 5 zeigte 7.822 abweichende Seitenpixel beim hellen 480-pt-Fenster.
  Die archivierte Seite hatte noch den 360-pt-Umbruch. Lauf 6 verglich alle
  16 Kombinationen aus 360, 480, 940 und 1280 × 520 pt, hell/dunkel und
  normal/privat. Gegen den bisherigen Zeichenweg im selben Zustand wichen
  jeweils **null Seitenpixel** ab. Ein erzwungenes Neuzeichnen der Leiste
  samt Fensterkomposition dauerte in diesem Bibliothekslauf 3.695 bis
  10.442 µs. Die archivierten Stichproben liegen bei 4.065 bis 12.994 µs.
  Das ist kein Leistungsnachweis.
* Lauf 6 hatte 445 bestandene Tests und zwei Fehler am selben Gruppenhinweis.
  Er begann bei 34 pt, der sichtbare Bereich bei 74 pt. Nur 26 Pixel der
  Überlagerung unterschieden sich. Der Hinweis beginnt jetzt unter den Leisten.
  Nach dem Ersetzen einer langen Adresse blieb der Text links außerhalb
  des Feldes. Der Bildtest zählt nun sichtbare Schriftpixel und prüft den
  ersten Textversatz.

### Bildnachweis

`browser/rune_tests.rs` verwendet eine Inline-Seite, 32 synthetische Tabs,
ein flüchtiges Profil und Downloadzustände ohne Dateiübertragung. Der lange
Host steht ausschließlich im Adresseditor. Die Probe löst keine externe
Navigation aus. Die Bilder zeigen den vollständigen Inhalt von `Browser::draw`
ohne Systemdekoration. Die Darstellung wartet auf den angeforderten Viewport
und die Hintergrundfarbe der Seite. Separate Pixelproben prüfen Tabstreifen
und Werkzeugleiste. Die Serie wechselt die Farben im selben Fenster.

`target/rune-frames/rune/index.csv` wird erst nach allen Bildprüfungen geschrieben.
Jede Zeile nennt PNG, Maße und die Anzahl abweichender Pixel oberhalb und
unterhalb von 74 pt. `live` bezeichnet den expliziten Referenzdurchlauf im
Speicher. Die Rune-Aufnahme wird aus der gespeicherten PNG zurückgelesen.
Die Leiste muss mehr als 100 Pixel ändern. Ohne Überlagerung muss der Rest
pixelgleich bleiben, mit Menü, Liste oder Hinweis müssen auch dort mehr als
100 Pixel anders sein. Die letzten drei Spalten vergleichen zusätzlich das
unveränderte Archiv unter `baseline`, soweit vorhanden. Bei veraltetem
hellem Layout wird jede Zeile gegen das Bild der vorigen Breite samt weißem
Rand geprüft. `frames.csv` enthält die Zeiten und den RSS des gesamten
parallelen Testprozesses.

Die 360-pt-Bedienbilder zeigen Hostende, Fokus, Unicode, Tabmenü, angehefteten
Tab ohne Icon, Ton neben Schließen, Downloadliste mit Pause, Fortschritt und
Speicheranfrage, Downloadmenü, Gruppenhinweis und Tabsuche. Der Test betätigt
Fortsetzen, Pause und Entfernen. Er prüft die Trefferflächen für weitere
Aktionen ohne Dateien zu öffnen, im Finder zu zeigen oder zu speichern.

* `switch_close_edit_ime_escape_enter_and_traverse` bedient den Browser über seine
  Eingabeschnittstelle. Weitere Tests prüfen die Position des zugänglichen
  ⓘ-Knopfs und ein neu geöffnetes isoliertes Schreibprofil mit 125 % Standardzoom.
  Letzterer setzt den Store direkt. Formularbedienung und Prozessneustart bleiben offen.
* `ui/chrome.rs` prüft Geometrie, Farbkontrast und Hostbereich.
  Nur der separate Lauf prüft in `ui/rune.rs` auch `Runtime::frame`, CPU-Pixel,
  Glyphen, Fokus, Listen und Rune-Zeigerereignisse bei 1× und 2×.
  Der Bildtest verwirft Fenster mit fehlgeschlagener Rune-Aufnahme und zählt
  die tatsächlich gezeichneten Überlagerungen.
* Laufzeit, Speicher und Paketgröße sind offen. Auf jedem Zielsystem zwei gleich
  optimierte Fenster mit lokalen identischen Daten und frischen Profilen vergleichen.
  Je fünf Kaltstarts und warme Durchgänge messen. Median bis zum ersten vollständigen
  Frame, Eingabe bis Darstellung, Peak und Ruheverbrauch aller Prozesse sowie Bytes
  von Programm und Paket aufzeichnen. Die Grenzen für Zeit und Speicher aus
  ARCHITECTURE.md anwenden. Testprogrammgröße und Test-RSS sind dafür ungeeignet.

## Fenstervertrag

`browser.rs::prepare` liefert `ui::State`. Rune zeichnet mit `El`, `Runtime` und
Kit-Glyphen. Ein Host pro Leiste und einer für aufklappende Flächen halten den letzten
Zustand. Die Wiederverwendung verlangt identischen Inhalt, Farben, Größe und
Skalierung. Bei einer Änderung wird der Rune-Baum neu erzeugt. Eine bloße
Invalidierung konnte die alte Aufnahme liefern. Neue interne Flächen und
Dialoge können eigene Varianten von `Content` mit einem eigenen `Host` für
unabhängige Lebensdauer verwenden. `capture_subtree_pixels` liefert RGBA an die vorhandene Komposition. Die
temporäre Bild-ID wird nach der Rasterung entfernt. Bei fehlgeschlagener CPU-Aufnahme,
zu großen Flächen, sehr schmalen Feldern, Fragen und Vollbild bleibt die bestehende
Darstellung verfügbar. Kein neuer Grafikpfad für Webseiten. `platform/embed.rs`
bietet mit `LayerHost` eine GPU-Oberfläche mit eigenem Präsentationszyklus. Für eine
spätere Anbindung wären sichere Plattformadapter, Lebensdauer der Oberfläche,
Resize, Ruhezustand und Synchronisierung mit der Kachelkomposition zu prüfen.

Zeiger, Tastatur, IME, Zwischenablage, Zoom und der zugängliche Baum bleiben in
Leanium. Rune-Presses werden im isolierten Test gegen die Fensterzonen geprüft.
Im laufenden Fenster löst allein der Browser Aktionen aus. Das vermeidet doppelte
Navigation und erhält Drag, Modifikatoren und die Prüfung des aktuellen Dokuments.
Auswahl, Caret und IME-Text werden weiterhin mit den Metriken von `Toolbar::offset_at`
gezeichnet. Bei Platzmangel wird der Host von hinten eingepasst. Die vollständige
Adresse bleibt im Editor. Rune misst den fett gesetzten Host durch die Position
eines nachfolgenden Elements. Die Kürzung erfolgt an Graphemgrenzen. Der Test
vergleicht auch zwei Feldbilder mit unterschiedlichem letztem Hostzeichen.

Gestaltung in `ui/chrome.rs` und `ui/rune.rs` mit hellem und dunklem Schema,
eigenem Privatstreifen, 13 pt Grundschrift, 12 pt Hinweisen, 16 pt Symbolen,
28 pt hohen Tabs und Feldern, 6 pt Feldradius, 10 pt Menüradius und 2 pt Fokus.
Keine zusätzlichen Animationen. Plattformschrift mit Rune-Fallback. Der Streifen
behält vorerst 34 pt und die Werkzeugleiste 40 pt, damit Seitenursprung und
bestehende Koordinaten erhalten bleiben. 36 pt, durchgehend mindestens 28 pt
Trefferflächen, Schriftauflösung, Tastaturfokus für inaktive Tabs und die
22/15-pt-Hierarchie interner Seiten sind noch abzugleichen.

## Flächen und Abnahme

Pfade beziehen sich auf `crates/lean_window/src`, Testdateien auf `../tests`.
„Probe“ bezeichnet vorbereiteten Rune-Code ohne Abnahme. „Offen“ bezeichnet den
bisherigen Zeichenweg. Integrations- und Systemtests sind zusätzliche Prüfungen
außerhalb des Bibliothekslaufs.

| Fläche und Quellen | Aktionen und Zustände | Prüfung und Stand |
|---|---|---|
| Fensterrahmen, `main.rs`, `mac.rs`, `placement.rs`, `browser/house.rs`, `recover.rs` | Verschieben, mehrere Fenster, privat, Wiederherstellung, Vollbild | Offen. `window.rs`, `windows.rs`, `recover.rs`, Systemknöpfe und DPI-Wechsel |
| `ui.rs`, `browser/{tabs,groups,drag,sound,capture}.rs` | Wechseln, schließen, neu, Übersicht, viele Tabs, angeheftet, gruppieren, Mehrfachauswahl, Ton, Aufnahme | Probe für sichtbare Tabs und Knöpfe. Gruppenüberschrift, Favicons, Ton, Aufnahmesignale und Drag bleiben erhalten. `tab_row.rs`, `tab_menu.rs`, Tastatur und Überlauf |
| `browser.rs`, `urlbar.rs`, `hosts.rs`, `input.rs`, `clipboard.rs`, `browser/{paste,copy,zoom,pinch,swipe}.rs` | Zurück, vor, Laden/Stopp, Adresse, Auswahl, IME, Kopieren, Zoom | Probe mit bestehendem Editor. `editable.rs`, `zoom_menu.rs`, Doppelklick, Ziehen, Rechtsklick, ⌘/Ctrl+L, Einfügen und Zoom 25–500 % |
| `browser/user.rs`, `browser/user/{queries,open_tabs}.rs`, `visits.rs`, `browser/spelling.rs` | Vorschläge, Tab- und Seitensuche, Treffer, keine Treffer, Auswahl per Pfeiltasten | Probe für gemeinsame Liste und Feldhintergrund. `find.rs`, Escape, lange Treffer und keine unbestellten Suchanfragen |
| `browser/menu.rs`, `browser/menu/{tab,marks,files,media,cards,clear}.rs` | Kontextmenüs, Untermenüs, deaktivierte Aktionen, Löschen, Abbruch | Probe für Listen. `tab_menu.rs`, `zoom_menu.rs`, Maus und Tastatur an allen Fensterrändern |
| `browser/menu/site.rs`, `permissions.rs`, `browser/{permissions,asks}.rs` | Ursprung, fünf Rechte, Häkchen, Fragen, Erlauben, Blockieren, Escape | Probe für Menü und Werte. Fragen offen. `permissions.rs`, lokaler Ursprung mit Port, Umbruch, Seitenwechsel, unveränderte Entscheidung nach Escape, VoiceOver |
| `pages.rs`, `settings.rs`, `browser/user.rs`, `filters.rs`, `browser/{blocker,translation,updates}.rs` | Neuer Tab, Startseite, Suche, Standardbrowser, Zoom, Prozesse, WebGL, Übersetzung, Filter, Updates, Daten löschen | Offen. Interne HTML-Formulare mit Herkunftsprüfung erhalten. Verwaltungsleiste 180 pt, Inhalt bis 640 pt, Stapelung unter 720 pt, 44-pt-Zeilen, gemeinsame Speicheraktion und Neustart prüfen |
| `visits/list.rs`, `bookmarks.rs`, `browser/marks.rs`, `import.rs`, `shelved.rs` | Verlauf filtern/löschen, Lesezeichen bearbeiten, Ordner, Import, Leiste, geschlossene Tabs | Offen außer Menüs. `bookmark_bar.rs`, leer/voll, 36-pt-Zeilen mit Host, private Grenzen |
| `downloads.rs`, `downloads/`, `browser/{list,files,luggage}.rs`, `ui.rs` | Fortschritt, Pause, Abbruch, Fortsetzen, Speichern, Finder, Ordner | Probe für Downloadliste. `downloads.rs`, Fehler und Überlauf. Breite bis 380 pt, bei 360 pt mit gemeinsamer Geometrie für Zeichnung, Eingabe und Vorlesefunktion |
| `browser/{dialogs,leave,passwords,vault,addresses,webauthn}.rs`, `generator.rs`, `addresses.rs` | JS-Dialoge, Verlassen, Anmeldungen, PIN, Tresor, Adressdaten, Vorschläge | Offen außer gemeinsamen Listen. `dialogs.rs`, `far_dialogs.rs`, `passwords.rs`, `vault.rs`, nur synthetische Daten |
| `ext/`, `browser/{extend,panes,notices,notification}.rs`, `ui/cards.rs` | Erweiterungsknöpfe, Badges, Popup, Seitenleiste, Meldungen, Aktionen | Offen außer Menüs. `extensions.rs`, private Freigabe und Fokuswechsel. Erweiterungsdokumente bleiben Engine-Inhalt |
| `browser/{dev,stage,trouble,lost}.rs`, `trouble.rs`, `stats.rs`, `ui.rs` | DevTools, Medienmenü, Bild-in-Bild, Offline, Absturz, Wiederholen, Fortschritt, Vollbildhinweise | Probe für Textpanels und Listen. Rest offen. `media.rs`, `recover.rs`, Fehler auslösen und erneut laden |
| `browser/access.rs`, `browser/access/`, `browser/{print,outside}.rs`, `mac.rs`, `../lean_sys/src` relativ zum Crate | Zugängliche Namen, Fokus, Dateiwahl, Teilen, Druck, Schlüsselbund, Systemabfragen | Systemdialoge nativ belassen. `access.rs`, VoiceOver, Linux mit Orca und Windows mit Narrator sowie echte IME und Zwischenablage offen |
| `lean_shell/src/{dialogs,controls,paper_page}.rs`, `lean_shell/src/security/blocked.rs`, `lean_window/src/{favors,handles,scroll}.rs` | Blockierte Navigation, Dokumentansicht, Auswahl, Scrollleisten und Medienbedienung | Browserhinweise offen. Website-Inhalte und ihre eigenen Bedienelemente bleiben in der Engine. `media.rs`, Seiteneingabe, Frames und Prozessmodus prüfen |

Keine Umstellung des Standards vor nachgewiesener Funktionsgleichheit auf macOS,
Linux und Windows. Keine Änderungen an Profilformaten, Sicherheitsentscheidungen,
Anmeldeverfahren oder Prozessgrenzen.
