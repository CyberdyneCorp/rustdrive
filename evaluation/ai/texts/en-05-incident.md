# Incident report: login failures on 9 February 2026

**Duration:** 10:42 to 11:27 (45 minutes)
**Effect:** about 12 % of logins failed. Nobody lost data.

A certificate on one of three login servers had expired. The load balancer kept sending requests to it, because its health check used plain HTTP and never saw the certificate.

What we changed:

1. The health check now uses HTTPS.
2. Certificates are renewed 30 days before they expire, and an alert fires at 14 days.
3. The runbook says how to take one server out of rotation.

What went well: the first alert came after three minutes.
