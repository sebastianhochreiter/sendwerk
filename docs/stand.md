# Stand und naechste Schritte

Kurzfassung fuer die interne Ablage. Technische Details stehen in `README.md`,
hier steht, was laeuft, was fehlt und was als naechstes dran ist.

## Was heute laeuft

`cargo test` laeuft gruen durch, sechsundvierzig Tests, verteilt auf vier Crates:

- `sendwerk-core`: Rechnung der Chunk-Grenzen, Zustandsmaschine der Transfers,
  Ablauf, Download-Limits, SHA-256 ueber die gespeicherten Bytes
- `sendwerk-storage`: Chunks als Dateien, Schreiben ueber temporaere Datei plus
  `rename`, damit nie eine halbe Datei sichtbar wird
- `sendwerk-db`: die Transfer-Tabelle in einer eingebetteten Datenbank (`redb`),
  ein File neben den Chunks, jede Schreiboperation eine Transaktion
- `sendwerk-api`: die HTTP-Oberflaeche mit Tests, die echte Anfragen schicken

Zusaetzlich einmal von Hand gegen den laufenden Prozess geprueft: Transfer
anlegen, Datei anmelden, drei Chunks hochladen, ein zu frueh abgeschicktes
`complete` bekommt 409 mit der offenen Datei, danach 200 und `available`, der
Download liefert exakt die zwoelf Bytes zurueck. Auf der Platte liegen drei
Dateien, eine je Chunk.

## Was bewusst noch fehlt

Kein Aufraeumen abgelaufener Transfers. Sie werden beim Lesen mit 410
beantwortet, ihre Chunks bleiben aber auf der Platte. Das ist der naechste
Punkt, weil sonst die Platte vollaeuft.

Keine Anmeldung, keine Oberflaeche, keine Mail, kein S3. Bewusst in dieser
Reihenfolge, weil jede Schicht auf der vorigen aufsetzt.

## Neustart-Test von Hand

Prozess gestartet, Transfer mit drei Chunks angelegt, `complete`, Prozess
beendet, neu gestartet: der Transfer stand danach auf `available`, der
Download-Zaehler hatte den Wert von vor dem Neustart, und das Limit von zwei
Downloads griff weiterhin. Die Datenbank ist eine Datei von 1,5 MB fuer einen
Transfer, die Chunks liegen daneben im Verzeichnis.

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

## Betrieb

Der Dienst laeuft auf aim-node-02 als `sendwerk.service` unter dem Benutzer
`www-data`, gebunden an 127.0.0.1:8093, Daten unter `/var/lib/sendwerk`.

Erreichbar ist er unter `https://files.sebastianhochreiter.at/sendwerk/`, ueber
dieselbe nginx-Instanz wie die Landingpage, mit `proxy_pass` auf 8093. Der
Zugangscode steht in `/etc/systemd/system/sendwerk.service` und in
`/data/cache/scratch/sendwerk-code.txt`.

Die Stueckelgroesse ist dort auf 1 MiB gesetzt, weil das vorgeordnete
Proxy-Paar alles ueber etwa 2 MB mit 413 abweist; 2 MB gingen noch durch, 3 MB
nicht. Auf einem Host ohne diese Grenze bleibt der Standard von 5 MiB richtig.

## Oberflaeche

Zwei Seiten, keine technischen Begriffe. Die Senderseite nimmt mehrere Dateien
per Ziehen oder Auswahl, zeigt je Datei den Fortschritt, bietet Gueltigkeit und
Download-Limit als Auswahl und gibt am Ende einen Link zum Kopieren. Die
Empfaengerseite listet die Dateien mit Groesse, einzeln oder alles als ZIP, dazu
Gueltigkeit und Download-Zaehler. Deutsch und Englisch umschaltbar, ohne externe
Schriften oder Assets.

## Mail und Wiederaufnahme

Mail laeuft ueber einen eigenen Werkmail-Workspace `Sendwerk` mit der Domain
`sendwerk.sebastianhochreiter.at`, drei DKIM-CNAMEs in Cloudflare, eigenem
SMTP-Zugang und dem Absender `Sendwerk <sendwerk@sendwerk.sebastianhochreiter.at>`.
Die Adresse `info@sebastianhochreiter.eu` ist als Testempfaenger bestaetigt.

Ein unterbrochener Upload wird im Browser gemerkt und beim naechsten Besuch
angeboten. Die Dateien muessen erneut gewaehlt werden, gesendet wird nur was
laut Server noch fehlt.

## Konten

Es gibt lokale Konten mit Argon2id und Sitzungen als Zufallstoken im HttpOnly-Cookie
(30 Tage). Anmeldung und Registrierung liegen unter `/login` und `/register`.
Mit `SENDWERK_AUTH_REQUIRED=1` kommt man nur angemeldet auf die Sendeseite.
SAML und OIDC sind vorbereitet: die Knoepfe erscheinen, sobald
`SENDWERK_SAML_IDP_METADATA` beziehungsweise `SENDWERK_OIDC_ISSUER` gesetzt sind.
Die Flows selbst sind noch nicht implementiert.

## Naechste Schritte

1. Aufraeum-Task fuer abgelaufene Transfers, dazu die Postgres-Variante des
   Repository-Traits fuer mehrere Instanzen
2. Lokale Benutzer und SAML, dazu ein `fake`-Backend wie bei FileSender
3. Oberflaeche: Upload mit Fortschritt, Download-Seite
4. Gast-Vouchers, Versand von Links, Quittungen
5. S3 hinter demselben `ChunkStore`
