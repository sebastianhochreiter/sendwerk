# Demo instance

The public demo runs at <https://demo.sendwerk.eu/> and is meant to be opened
without an account. It uses one public access code, wipes its database and
chunks every hour and caps every transfer at 60 MB and twelve files.

`SENDWERK_DEMO=1` turns off mail, shortens transfer validity to at most one day
and records the demo limits; `SENDWERK_AUTH_REQUIRED=0` removes the sign-in wall
so visitors reach the upload page after entering the code. Do not reuse this
setting for an instance that stores real files.

Install the binary, the environment file, the service and the hourly wipe timer.
The nginx server listens on 8101 and Traefik forwards `demo.sendwerk.eu` to it,
the same pattern as `files.sendwerk.eu`. The access code in the environment is
public by design and appears in the README.
