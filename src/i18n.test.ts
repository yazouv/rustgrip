import { afterEach, describe, expect, it } from "vitest";
import { LANGS, setLang, t, tn, translateBackend } from "./i18n";

/** Every dictionary file: "./i18n/<lang>/<area>.ts". */
const dicts = import.meta.glob<Record<string, string>>("./i18n/*/*.ts", { eager: true, import: "default" });
const langOf = (file: string) => file.split("/")[2];
const areaOf = (file: string) => file.split("/")[3];
/** {placeholders} of t(), and $1, $2... of the backend patterns. */
const vars = (s: string) => [...s.matchAll(/\{(\w+)\}|\$(\d)/g)].map((m) => m[1] ?? `${m[2]}`).sort();

describe("i18n", () => {
  afterEach(() => setLang("en", false));

  it("falls back to English and fills placeholders", () => {
    expect(t("Something without translation {x}", { x: "ok" })).toBe("Something without translation ok");
    setLang("fr", false);
    expect(t("Something without translation")).toBe("Something without translation");
  });

  it("uses each language's plural rule", () => {
    expect(tn(0, "{n} row", "{n} rows")).toBe("0 rows");
    expect(tn(1, "{n} row", "{n} rows")).toBe("1 row");
    setLang("fr", false);
    // French: 0 and 1 are singular; numbers use the French grouping.
    expect(tn(0, "{n} row", "{n} rows")).toBe(t("{n} row", { n: 0 }));
    expect(tn(1500, "{n} row", "{n} rows")).toBe(t("{n} rows", { n: 1500 }));
  });

  it("translates backend errors, keeping their variable parts", () => {
    expect(translateBackend("Not connected")).toBe("Not connected");
    setLang("fr", false);
    expect(translateBackend("Not connected")).toBe("Non connecté");
    expect(translateBackend("Statement 2 failed: no such table: x. Nothing was changed.")).toBe(
      "L'instruction 2 a échoué : no such table: x. Rien n'a été modifié.",
    );
    expect(translateBackend("some database error")).toBe("some database error");
    expect(translateBackend("Foreign key violations: posts rowid 3 → users. Nothing was changed.")).toBe(
      "Violations de clé étrangère : posts rowid 3 → users. Rien n'a été modifié.",
    );
    expect(translateBackend('Index "i" uses the dropped column "a": it won\'t be recreated')).toBe(
      "L'index « i » utilise la colonne supprimée « a » : il ne sera pas recréé",
    );
    expect(translateBackend('The SSH key C:\\Users\\me\\.ssh\\id_ed25519 is protected by a passphrase: enter it in "Key passphrase"')).toBe(
      "La clé SSH C:\\Users\\me\\.ssh\\id_ed25519 est protégée par une phrase de passe : saisissez-la dans « Phrase de passe de la clé »",
    );
    expect(translateBackend("Can't decrypt the SSH key ~/.ssh/id: wrong passphrase? (cryptographic error)")).toBe(
      "Impossible de déchiffrer la clé SSH ~/.ssh/id : phrase de passe incorrecte ? (cryptographic error)",
    );
  });

  it("translates SSH agent and jump host errors", () => {
    setLang("fr", false);
    expect(translateBackend("None of the SSH agent's keys was accepted for deploy@10.0.0.5")).toBe("Aucune clé de l'agent SSH n'a été acceptée pour deploy@10.0.0.5");
    expect(translateBackend("The SSH agent holds no keys: add one with ssh-add")).toBe("L'agent SSH ne contient aucune clé : ajoutez-en une avec ssh-add");
    expect(translateBackend("The jump host can't reach the SSH server db-gw:22 (SSH: Channel open failure)")).toBe(
      "L'hôte de rebond ne peut pas joindre le serveur SSH db-gw:22 (SSH: Channel open failure)",
    );
    expect(
      translateBackend(
        "SSH host key for 10.0.0.5:22 via bastion:22 has CHANGED (expected SHA256:a, got SHA256:b). Refusing to connect: this could be a man-in-the-middle attack.",
      ),
    ).toBe(
      "La clé d'hôte SSH de 10.0.0.5:22 via bastion:22 a CHANGÉ (attendue SHA256:a, reçue SHA256:b). Connexion refusée : il pourrait s'agir d'une attaque de l'homme du milieu.",
    );
  });

  it("translates Redis errors", () => {
    setLang("fr", false);
    expect(translateBackend("This is a Redis connection: SQL features don't apply to it")).toBe("C'est une connexion Redis : les fonctions SQL ne s'y appliquent pas");
    expect(translateBackend("The key is now a hash, not a list")).toBe("La clé est maintenant de type hash, pas list");
    expect(translateBackend('A key named "user:1" already exists')).toBe("Une clé nommée « user:1 » existe déjà");
    expect(translateBackend('"abc" isn\'t a number')).toBe("« abc » n'est pas un nombre");
    expect(
      translateBackend("Connection lost: broken pipe. The console reconnects on the next command (SELECT, MULTI and the other session state start over)."),
    ).toBe("Connexion perdue : broken pipe. La console se reconnecte à la prochaine commande (SELECT, MULTI et le reste de l'état de session repartent de zéro).");
    // Server errors pass through.
    expect(translateBackend("WRONGTYPE Operation against a key holding the wrong kind of value")).toBe("WRONGTYPE Operation against a key holding the wrong kind of value");
  });

  it("translates MongoDB errors", () => {
    setLang("fr", false);
    expect(translateBackend("The document changed meanwhile: reload it and edit it again")).toBe(
      "Le document a été modifié entre-temps : rechargez-le et modifiez-le à nouveau",
    );
    expect(translateBackend("Line 2, column 14: unexpected '}'")).toBe("Ligne 2, colonne 14 : unexpected '}'");
    expect(translateBackend("Authentication failed: bad user")).toBe("Échec de l'authentification : bad user");
    expect(translateBackend("eval() isn't supported (the console isn't a JavaScript shell)")).toBe(
      "eval() n'est pas pris en charge (la console n'est pas un shell JavaScript)",
    );
  });

  it("translates ClickHouse errors", () => {
    setLang("fr", false);
    expect(translateBackend("Can't reach the ClickHouse server at db:8123: error sending request")).toBe(
      "Impossible de joindre le serveur ClickHouse sur db:8123 : error sending request",
    );
    expect(translateBackend("db:8123 doesn't answer in TLS: turn TLS off, or use ClickHouse's HTTPS port (8443 by default)")).toBe(
      "db:8123 ne répond pas en TLS : désactivez TLS, ou utilisez le port HTTPS de ClickHouse (8443 par défaut)",
    );
    expect(translateBackend("This feature doesn't support ClickHouse yet")).toBe("Cette fonction ne prend pas encore en charge ClickHouse");
    // The server's own errors pass through.
    expect(translateBackend("Code: 81. DB::Exception: Database nope does not exist. (UNKNOWN_DATABASE)")).toBe(
      "Code: 81. DB::Exception: Database nope does not exist. (UNKNOWN_DATABASE)",
    );
  });

  it("translates SQLite over SSH messages", () => {
    setLang("fr", false);
    expect(translateBackend("SQLite 3.45.3 over SSH · /srv/app/database/database.sqlite · WAL mode (its -wal and -shm files sit next to it) · read-only: the file isn't writable by deploy@web")).toBe(
      "SQLite 3.45.3 via SSH · /srv/app/database/database.sqlite · mode WAL (ses fichiers -wal et -shm sont à côté) · lecture seule : le fichier n'est pas accessible en écriture pour deploy@web",
    );
    expect(translateBackend("sqlite3 3.45.3 over SSH · /home/me/new.db doesn't exist yet: it will be created when you connect")).toBe(
      "sqlite3 3.45.3 via SSH · /home/me/new.db n'existe pas encore : il sera créé à la connexion",
    );
    expect(translateBackend("database is locked: another process (the application?) kept the database locked for more than 5 s. Try again.")).toBe(
      "database is locked : un autre processus (l'application ?) a gardé la base verrouillée plus de 5 s. Réessayez.",
    );
    expect(translateBackend('/srv/x.db doesn\'t exist on the server. Check the path, or tick "Create the database file if it doesn\'t exist" to start a new database there.')).toBe(
      "/srv/x.db n'existe pas sur le serveur. Vérifiez le chemin, ou cochez « Créer le fichier de base de données s'il n'existe pas » pour y démarrer une nouvelle base.",
    );
    expect(
      translateBackend(
        "SQLite over SSH: the SSH connection was lost (Disconnected). The session will be reopened on the next query: an open transaction was rolled back, and temporary tables, ATTACHed databases and PRAGMA settings are gone.",
      ),
    ).toBe(
      "SQLite via SSH : la connexion SSH a été perdue (Disconnected). La session sera rouverte à la prochaine requête : une transaction ouverte a été annulée, et les tables temporaires, bases attachées (ATTACH) et réglages PRAGMA sont perdus.",
    );
  });

  it("translates TLS client certificate errors", () => {
    setLang("fr", false);
    expect(translateBackend("The server rejected the client certificate (UnknownCA)")).toBe("Le serveur a refusé le certificat client (UnknownCA)");
    expect(translateBackend("Can't read the client key C:\\certs\\client.key: Access is denied. (os error 5)")).toBe(
      "Impossible de lire la clé client C:\\certs\\client.key : Access is denied. (os error 5)",
    );
    expect(
      translateBackend(
        "The client key /certs/c.key is protected by a passphrase, which RustGrip can't use. Save a copy without it (openssl pkey -in key.pem -out key-plain.pem) and keep that file private.",
      ),
    ).toBe(
      "La clé client /certs/c.key est protégée par une phrase de passe, que RustGrip ne sait pas utiliser. Enregistrez-en une copie sans phrase de passe (openssl pkey -in key.pem -out key-plain.pem) et gardez ce fichier privé.",
    );
    expect(translateBackend("The client key doesn't match the client certificate")).toBe("La clé client ne correspond pas au certificat client");
  });

  it("translates the execution plan errors", () => {
    setLang("fr", false);
    for (const msg of [
      "Nothing to explain: put the cursor on a statement",
      "Explain works on one statement: put the cursor on it or select only that statement",
      "SQLite has no EXPLAIN ANALYZE: use Explain without Analyze",
      "Analyze runs the statement, and MySQL / MariaDB can't always undo a write (MyISAM tables, implicit commits): only SELECT statements are analyzed there. Use Explain without Analyze for this one.",
    ]) {
      expect(translateBackend(msg)).not.toBe(msg);
    }
  });

  it("entries keep the English placeholders, and aren't empty", () => {
    const problems: string[] = [];
    for (const [file, dict] of Object.entries(dicts)) {
      for (const [en, tr] of Object.entries(dict)) {
        if (!tr.trim()) problems.push(`${file}: empty entry for "${en}"`);
        else if (vars(en).join() !== vars(tr).join()) problems.push(`${file}: "${en}" → "${tr}" (placeholders differ)`);
      }
    }
    expect(problems).toEqual([]);
  });

  it("the same English text has one translation everywhere, in each language", () => {
    const seen = new Map<string, [string, string]>();
    const conflicts: string[] = [];
    for (const [file, dict] of Object.entries(dicts)) {
      for (const [en, tr] of Object.entries(dict)) {
        const key = `${langOf(file)}:${en}`;
        const prev = seen.get(key);
        if (prev && prev[1] !== tr) conflicts.push(`"${en}": "${prev[1]}" (${prev[0]}) vs "${tr}" (${file})`);
        else seen.set(key, [file, tr]);
      }
    }
    expect(conflicts).toEqual([]);
  });

  it("every language translates the same texts as French, area by area", () => {
    const keys = (lang: string, area: string) => Object.keys(dicts[`./i18n/${lang}/${area}`] ?? {}).sort();
    const areas = Object.keys(dicts).filter((f) => langOf(f) === "fr").map(areaOf);
    const problems: string[] = [];
    for (const lang of LANGS.map((l) => l.id).filter((l) => l !== "en" && l !== "fr")) {
      for (const area of areas) {
        const fr = keys("fr", area);
        const other = new Set(keys(lang, area));
        const missing = fr.filter((k) => !other.has(k));
        const extra = [...other].filter((k) => !fr.includes(k));
        if (missing.length) problems.push(`${lang}/${area}: missing ${missing.map((k) => JSON.stringify(k)).join(", ")}`);
        if (extra.length) problems.push(`${lang}/${area}: not in French ${extra.map((k) => JSON.stringify(k)).join(", ")}`);
      }
      const stray = Object.keys(dicts).filter((f) => langOf(f) === lang && !areas.includes(areaOf(f)));
      if (stray.length) problems.push(`${lang}: files French doesn't have: ${stray.join(", ")}`);
    }
    expect(problems).toEqual([]);
  });

  it("uses each language's plural rule and number format", () => {
    setLang("de", false);
    expect(tn(0, "{n} row", "{n} rows")).toBe(t("{n} rows", { n: 0 }));
    expect(tn(1, "{n} row", "{n} rows")).toBe(t("{n} row", { n: 1 }));
    expect(t("{n} rows", { n: 1500 })).toContain("1.500");
  });

  it("translates backend errors in every language", () => {
    for (const lang of ["es", "de", "it"] as const) {
      setLang(lang, false);
      const msg = translateBackend("Statement 2 failed: no such table: x. Nothing was changed.");
      expect(msg).not.toBe("Statement 2 failed: no such table: x. Nothing was changed.");
      expect(msg).toContain("no such table: x");
      expect(translateBackend("Not connected")).not.toBe("Not connected");
    }
  });
});
