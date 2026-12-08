-- The schema of the current database's own schema, one line per column, constraint, index, and
-- function, in a stable order, so two databases' schemas compare as text. A function is its
-- signature: what it does is its migration's tests'.
SELECT line FROM (
  SELECT 1 AS kind, c.relname AS owner, a.attnum::int AS position,
    format('column %s.%s %s%s%s%s', c.relname, a.attname, format_type(a.atttypid, a.atttypmod),
      CASE WHEN a.attcollation <> 0 AND a.attcollation <> t.typcollation
        THEN ' COLLATE ' || quote_ident(co.collname) ELSE '' END,
      CASE WHEN a.attnotnull THEN ' NOT NULL' ELSE '' END,
      coalesce(' DEFAULT ' || pg_get_expr(d.adbin, d.adrelid), '')) AS line
  FROM pg_attribute a
  JOIN pg_class c ON c.oid = a.attrelid
  JOIN pg_type t ON t.oid = a.atttypid
  LEFT JOIN pg_collation co ON co.oid = a.attcollation
  LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum
  WHERE c.relnamespace = current_schema()::regnamespace AND c.relkind = 'r'
    AND a.attnum > 0 AND NOT a.attisdropped
  UNION ALL
  SELECT 2, c.relname, 0,
    format('constraint %s.%s %s', c.relname, k.conname, pg_get_constraintdef(k.oid))
  FROM pg_constraint k
  JOIN pg_class c ON c.oid = k.conrelid
  WHERE c.relnamespace = current_schema()::regnamespace
  UNION ALL
  SELECT 3, i.tablename, 0, format('index %s', i.indexdef)
  FROM pg_indexes i
  WHERE i.schemaname = current_schema()
  UNION ALL
  SELECT 4, p.proname, 0,
    format('function %s(%s) returns %s, language %s', p.proname,
      pg_get_function_identity_arguments(p.oid), pg_get_function_result(p.oid), l.lanname)
  FROM pg_proc p
  JOIN pg_language l ON l.oid = p.prolang
  WHERE p.pronamespace = current_schema()::regnamespace
) lines
ORDER BY kind, owner, position, line
