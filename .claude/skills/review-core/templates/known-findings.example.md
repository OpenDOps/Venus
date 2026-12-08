<!--
Optional `--known <file>`: earlier finding titles, one per line, re-verified as a checklist in Step 4a.
Supply QUESTIONS (titles only), never conclusions, so blind-mode cleanliness is kept.
Lines starting with `#` are ignored. Generate it from earlier reviews with, for example:

    grep -oE '^\| \[[CHML][0-9]+\]\([^)]*\) \| [^|]+ \| [^|]+ \|' \
      docs/.../scale-audit-skilled.md | sed -E 's/^\| \[[CHML][0-9]+\]\([^)]*\) \| [^|]+ \| //; s/ \|+$//'

Example:
-->
Router read_set caps failover to 2 copies even with 3 in-sync copies
Health probe accepts HTTP 500 as healthy
accept_sql bypassed by `rand :: float()` with spaces
tls_config fails on the default empty REPL_TLS_CA
serve handles only Ctrl-C, not SIGTERM
search paginates before hydrate drops missing rows
Guarded-write reply echoes every written row
verify_rows splices peer-returned table names into SQL
raise_fence is unbounded and a copy can brick the lease
One oversized document wedges a wiki's writes
Rebuild stopped by node-is-down strands the copy failed
