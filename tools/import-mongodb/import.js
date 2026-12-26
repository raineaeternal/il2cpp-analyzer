// Copies the crashes of the old version from MongoDB to PostgreSQL.
//
//   node import.js              copy all crashes
//   node import.js --after ID   continue after this crash
//
// MongoDB is only read. Crashes that are already in PostgreSQL are skipped, so
// it is safe to run this again. The app can keep running. It adds the crashes to
// its search index within an hour, or when it starts.

import { MongoClient } from "mongodb";
import pg from "pg";

const PARALLEL = 8;

/** Fields with a column of their own. All others go into `extra`. */
const COLUMNS = {
    _id: "crash_id",
    userId: "user_id",
    libIl2CppBuildID: "lib_il2cpp_build_id",
    original: "original",
    uploadDate: "upload_date",
    stacktrace: "stacktrace",
    log: "log",
    gameVersion: "game_version",
    mods: "mods",
    backtrace: "backtrace",
    header: "header",
};
const IGNORED = new Set(["__v", "crashId"]);

const INSERT = `
    INSERT INTO crashes (${Object.values(COLUMNS).join(", ")}, extra)
    VALUES (${[...Object.keys(COLUMNS), "extra"].map((_, i) => `$${i + 1}`).join(", ")})
    ON CONFLICT (crash_id) DO NOTHING`;

/** PostgreSQL cannot store NUL characters or halves of characters. */
const clean = (text) => text.replaceAll("\0", "").toWellFormed();

const toText = (value) => (value == null ? null : clean(String(value)));

const toJson = (value) =>
    JSON.stringify(value, (_, v) => (typeof v === "string" ? clean(v) : v));

const toRow = (doc) => {
    const row = Object.keys(COLUMNS).map((field) => toText(doc[field]));
    const set = (field, value) => {
        row[Object.keys(COLUMNS).indexOf(field)] = value;
    };
    // Some old crashes only have the analyzed stack trace.
    set("original", toText(doc.original ?? doc.stacktrace));
    const date = doc.uploadDate == null ? NaN : new Date(doc.uploadDate);
    set("uploadDate", isNaN(date) ? null : date);
    const mods = Array.isArray(doc.mods) ? doc.mods : [];
    set(
        "mods",
        mods.length === 0
            ? null
            : toJson(mods.map((mod) => ({ name: mod?.name, version: mod?.version }))),
    );
    const extra = Object.entries(doc).filter(
        ([field]) => !(field in COLUMNS) && !IGNORED.has(field),
    );
    row.push(extra.length === 0 ? null : toJson(Object.fromEntries(extra)));
    return row;
};

const setting = (name) => {
    if (!process.env[name]) throw new Error(`${name} is not set`);
    return process.env[name];
};

const position = process.argv.indexOf("--after");
const after = position === -1 ? undefined : process.argv[position + 1];
const mongo = new MongoClient(setting("MONGODB_URI"));
const postgres = new pg.Pool({
    connectionString: setting("POSTGRES_URI"),
    max: PARALLEL,
    // Much faster. If the computer loses power, run the import again.
    options: "-c synchronous_commit=off",
});

try {
    const table = await postgres.query("SELECT to_regclass('crashes') AS name");
    if (table.rows[0].name === null) {
        throw new Error("There is no crashes table. Start the app once to create it");
    }

    const source = mongo.db().collection("crashes");
    const filter = after === undefined ? {} : { _id: { $gt: after } };
    const total = await source.countDocuments(filter);
    const failed = [];
    let read = 0;
    let copied = 0;

    const copy = async (doc) => {
        try {
            // Not `copied += await …`: that reads `copied` before it waits, and
            // the copies that run at the same time would overwrite each other.
            const { rowCount } = await postgres.query(INSERT, toRow(doc));
            copied += rowCount;
        } catch (err) {
            // A problem with this crash. All others, such as a lost connection,
            // end the import.
            if (!/^2[23]/.test(err.code ?? "")) throw err;
            failed.push(`${doc._id}: ${err.message}`);
        }
    };

    let batch = [];
    const finish = async () => {
        if (batch.length === 0) return;
        await Promise.all(batch.map(copy));
        const before = Math.floor(read / 1000);
        read += batch.length;
        if (Math.floor(read / 1000) > before || read === total) {
            console.log(`${read} of ${total} (up to ${batch.at(-1)._id})`);
        }
        batch = [];
    };
    for await (const doc of source.find(filter).sort({ _id: 1 }).batchSize(50)) {
        batch.push(doc);
        if (batch.length === PARALLEL) await finish();
    }
    await finish();

    console.log(
        `Copied ${copied} crashes. ` +
            `${read - copied - failed.length} were already there, ${failed.length} failed.`,
    );
    for (const line of failed) console.error(line);
    if (failed.length > 0) process.exitCode = 1;
} catch (err) {
    console.error(`Import failed: ${err.message}`);
    process.exitCode = 1;
} finally {
    await mongo.close();
    await postgres.end();
}
