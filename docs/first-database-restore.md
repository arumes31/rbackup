# Verify the first database backup

[Back to the README](../README.md) · [Operator guide](operator-guide.md)

Use one restore-point ID throughout. For a file-only host, skip the database steps and restore representative files as usual. This check is opt-in and does not change backup or maintenance jobs.

1. **Capture:** Before the backup, record each database dump expected for the host. Open the backup result and the restore point created by that job. Investigate every warning; a failed database dump can leave raw data files instead of a consistent dump. Confirm that each expected dump is listed in this restore point, not just an earlier one.
2. **Integrity:** Use a completed, offline repository copy and the exported key. Pass every expected dump by its exact path in this restore point (examples below). The command fails if a dump is missing or its stored contents cannot be verified. It writes no files and does not contact a database. The weekly maintenance check verifies dumps already present and inspects their headers; it cannot tell which dumps were expected but never captured.
3. **Restore:** Import the checked dump into a disposable database instance using the matching engine and version. Validate the expected database and query a known record or invariant. Document the host, restore-point ID, checks, and outcome; discard the test instance afterwards. Do not start a live service or load a dump into production to verify the backup.

```sh
rbackup dr-check-dumps /offline/repo /offline/repository.key app-host 20261219-193000 \
  '/_db/postgres/postgres.sql' '/_db/postgres/postgres/app.dump'
```

Replace the example ID and paths with those shown in the selected restore point. An integrity pass does not prove a dump is usable by the database engine.
