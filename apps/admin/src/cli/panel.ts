import {
  createFirstOwner,
  invitePanelMember,
  listPanelInvites,
  listPanelMembers,
  removePanelMember,
} from "../lib/server/access";
import { closeDb, getDb } from "../lib/server/db";

function parseArgs(argv: string[]): { flags: Record<string, string>; positional: string[] } {
  const flags: Record<string, string> = {};
  const positional: string[] = [];
  for (let index = 0; index < argv.length; index += 1) {
    const arg = argv[index];
    if (arg === undefined) continue;
    if (arg.startsWith("--")) {
      const key = arg.slice(2);
      const next = argv[index + 1];
      if (next === undefined || next.startsWith("--")) {
        flags[key] = "true";
      } else {
        flags[key] = next;
        index += 1;
      }
    } else {
      positional.push(arg);
    }
  }
  return { flags, positional };
}

function usage(): string {
  return `Usage: bun run admin <command> [options]

Commands:
  first-owner --issuer <idp-issuer> --subject <subject> --email <email>
      One-time creation of the first owner identity.
  invite --role <viewer|billing|operator|owner> (--email <email> | --issuer <idp-issuer> --subject <subject>)
      Invite an identity, or allow a company group through ADMIN_ALLOWED_GROUPS.
  remove (--issuer <idp-issuer> --subject <subject> | --email <email> | --user-id <id>)
      Revoke panel access and delete the person's active sessions.
  list
      List panel members and pending invites.`;
}

function requireFlag(flags: Record<string, string>, name: string): string {
  const value = flags[name]?.trim();
  if (!value) {
    console.error(`Missing required --${name}`);
    process.exit(2);
  }
  return value;
}

const { flags, positional } = parseArgs(process.argv.slice(2));
const command = positional[0] ?? flags._?.[0];

try {
  const db = getDb();
  switch (command) {
    case "first-owner": {
      const member = await createFirstOwner(db, {
        issuer: requireFlag(flags, "issuer"),
        subject: requireFlag(flags, "subject"),
        email: requireFlag(flags, "email"),
      });
      console.log(`Created first owner ${member.email} (${member.issuer} | ${member.subject})`);
      break;
    }
    case "invite": {
      const invite = await invitePanelMember(db, {
        role: requireFlag(flags, "role"),
        email: flags.email,
        issuer: flags.issuer,
        subject: flags.subject,
        createdBy: flags["created-by"],
      });
      console.log(
        `Created ${invite.role} invite for ${invite.email ?? `${invite.issuer} | ${invite.subject}`}`,
      );
      break;
    }
    case "remove": {
      const result = await removePanelMember(db, {
        issuer: flags.issuer,
        subject: flags.subject,
        email: flags.email,
        userId: flags["user-id"],
      });
      console.log(
        `Revoked ${result.membersRevoked} member(s), deleted ${result.sessionsDeleted} session(s), revoked ${result.invitesRevoked} invite(s)`,
      );
      break;
    }
    case "list": {
      const members = await listPanelMembers(db);
      const invites = await listPanelInvites(db);
      for (const member of members) {
        console.log(
          `member\t${member.email}\t${member.role}\t${member.source}\t${member.status}\t${member.issuer} | ${member.subject}`,
        );
      }
      for (const invite of invites) {
        console.log(
          `invite\t${invite.email ?? `${invite.issuer} | ${invite.subject}`}\t${invite.role}\t${invite.acceptedAt ? "accepted" : invite.revokedAt ? "revoked" : "pending"}`,
        );
      }
      break;
    }
    default:
      console.log(usage());
      if (command !== undefined && command !== "help") process.exitCode = 2;
  }
} catch (error) {
  console.error(error instanceof Error ? error.message : String(error));
  process.exitCode = 1;
} finally {
  await closeDb();
}
