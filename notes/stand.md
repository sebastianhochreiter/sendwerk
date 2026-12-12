# Stand und Betriebsnotizen

Intern. Absichtlich nicht unter `docs/`, weil jeder Pfad dort eine öffentliche
URL ist (GitHub Pages). Diese Datei ist ein Arbeitszettel, kein Produktversprechen.

## Was heute läuft

73 Tests über vier Crates (`cargo test --target x86_64-unknown-linux-musl`),
davon 19 in `sendwerk-api` (Domäne, ZIP, Login-Bremse, Sitzungen), 11 als
Ende-zu-Ende-Tests über die HTTP-Oberfläche, 30 in `sendwerk-core`, 6 in
`sendwerk-db`, 7 in `sendwerk-storage`.

Auf der Instanz nachgewiesen, nicht nur im Test: Upload mit Wiederaufnahme,
gestreamter Download, ZIP mit gültigen CRCs, Mail an ein echtes Postfach,
Neustart mit erhaltenem Transfer, Konten und Verwaltung, S3 gegen einen lokalen
Garage-Server.

## Was bewusst fehlt

SAML und OIDC: Die Knöpfe erscheinen, sobald die Variable gesetzt ist, beide
antworten 501. Der Ablauf selbst ist der nächste größere Brocken.

Verschlüsselung im Browser, Gutscheine für Gast-Uploads, Mandantenfähigkeit,
Pakete für Debian und Container.

## Betrieb

- Unit: `deploy/sendwerk.service`, Geheimnisse ausschließlich in
  `/etc/sendwerk/sendwerk.env` (600). Der Zugangscode stand eine Weile in der
  Unit selbst, dort ist er falsch: `systemctl cat` zeigt ihn.
- Proxy: `deploy/nginx-sendwerk.conf`. Präfix über `X-Forwarded-Prefix`, sonst
  zeigen Formulare und Umleitungen auf die Host-Wurzel.
- Chunk-Größe muss unter dem Body-Limit des Proxys liegen (1 MiB bei 12 MB Limit).
- Nach Änderungen an nginx `restart`, nicht `reload`.

## Fallen, die Zeit gekostet haben

- ZIP: Der Verzeichniseintrag muss die Datenlänge mitzählen, sonst zeigt jeder
  Eintrag nach dem ersten auf Müll. Der Test `the_directory_points_at_the_local_headers`
  fängt genau das.
- `pkill -f` mit einem Muster, das in der eigenen Kommandozeile steht, killt die
  eigene Shell. Über den Port die PID holen.
- Ein Testserver auf Port 8899 kollidiert mit dem lokalen Vorschau-Server.
