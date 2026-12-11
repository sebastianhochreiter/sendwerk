# Stand und naechste Schritte

Kurzfassung fuer die interne Ablage. Technische Details stehen in `README.md`,
hier steht, was laeuft, was fehlt und was als naechstes dran ist.

## Was heute laeuft

`cargo test` laeuft gruen durch, vierzig Tests, verteilt auf drei Crates:

- `sendwerk-core`: Rechnung der Chunk-Grenzen, Zustandsmaschine der Transfers,
  Ablauf, Download-Limits, SHA-256 ueber die gespeicherten Bytes
- `sendwerk-storage`: Chunks als Dateien, Schreiben ueber temporaere Datei plus
  `rename`, damit nie eine halbe Datei sichtbar wird
- `sendwerk-api`: die HTTP-Oberflaeche mit Tests, die echte Anfragen schicken

Zusaetzlich einmal von Hand gegen den laufenden Prozess geprueft: Transfer
anlegen, Datei anmelden, drei Chunks hochladen, ein zu frueh abgeschicktes
`complete` bekommt 409 mit der offenen Datei, danach 200 und `available`, der
Download liefert exakt die zwoelf Bytes zurueck. Auf der Platte liegen drei
Dateien, eine je Chunk.

## Was bewusst noch fehlt

Keine Datenbank. Die Transfers liegen im Speicher, ein Neustart verliert die
Tabelle, die Chunks bleiben liegen. Fuer den naechsten Schritt ist das der
erste Punkt.

Keine Anmeldung, keine Oberflaeche, keine Mail, kein S3. Bewusst in dieser
Reihenfolge, weil jede Schicht auf der vorigen aufsetzt.

## Umgebung auf diesem Rechner

Es gibt kein `cc`, kein `sudo` und keinen Root. Der Build laeuft deshalb gegen
musl, statisch gelinkt, und fuer Build-Skripte wird `zig cc` als C-Compiler
untergeschoben:

```
export PATH="$HOME/bin:$HOME/.cargo/bin:$PATH"
cargo build --release --target x86_64-unknown-linux-musl
```

`~/bin/cc` ist ein Einzeiler auf `/data/cache/scratch/zig-x86_64-linux-0.14.1/zig`.
Auf einem Rechner mit normalem Compiler braucht es das nicht.

## Naechste Schritte

1. Persistenz hinter einem Trait, Postgres-Implementierung, In-Memory-Variante
   fuer die Tests
2. Lokale Benutzer und SAML, dazu ein `fake`-Backend wie bei FileSender
3. Oberflaeche: Upload mit Fortschritt, Download-Seite
4. Gast-Vouchers, Versand von Links, Quittungen
5. S3 hinter demselben `ChunkStore`
