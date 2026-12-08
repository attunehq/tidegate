import pg from "pg";
import { DEVELOPMENT } from "./dev-identity.ts";

// The development organization and its two people, for `pnpm dev` and the browser test, so a
// fresh database has someone to sign in as through the stand-in for Google
// (`tools/dev-identity.ts`). `pnpm dev` runs it before the server starts (`.eph`):
// `node tools/seed-development.ts` seeds the database DATABASE_URL names.
//
// Plain SQL, not a command of the server's binary, so the image never carries development data.
// The organization has the one id a Tidegate's organization has, `org_default`, as the server's
// `create-organization` would make it, so that command refuses to make another here too.

/** Something that runs a statement: a pool or a client. */
interface Queryable {
  query(text: string, values?: ReadonlyArray<unknown>): Promise<unknown>;
}

/**
 * Makes the development organization and its admin and member, if this database lacks them.
 * Changes nothing that is already there, so it runs on every start.
 */
export async function seedDevelopment(database: Queryable): Promise<void> {
  const { organization, admin, member } = DEVELOPMENT;
  // One admin, and no history yet: the organization's own counts of both.
  await database.query(
    `INSERT INTO tenants (id, name, admins, last_change) VALUES ($1, $2, 1, 0)
     ON CONFLICT (id) DO NOTHING`,
    [organization.id, organization.name],
  );
  for (const [person, role] of [
    [admin, "admin"],
    [member, "member"],
  ] as const) {
    await database.query(
      `INSERT INTO people (id, email, name, created_at) VALUES ($1, $2, NULL, $3)
       ON CONFLICT (email) DO NOTHING`,
      [`user_dev${role}`, person.email, Date.now()],
    );
    await database.query(
      `INSERT INTO memberships (tenant_id, person_id, role)
       SELECT $1, id, $2 FROM people WHERE email = $3 ON CONFLICT DO NOTHING`,
      [organization.id, role, person.email],
    );
  }
}

if (import.meta.main) {
  const url = process.env["DATABASE_URL"];
  if (url === undefined || url === "") throw new Error("DATABASE_URL is unset.");
  const client = new pg.Client({ connectionString: url });
  await client.connect();
  try {
    await seedDevelopment(client);
  } finally {
    await client.end();
  }
  console.log(`Seeded the ${DEVELOPMENT.organization.name} organization.`);
}
