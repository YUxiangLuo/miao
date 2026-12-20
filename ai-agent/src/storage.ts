import { Database, type SQLQueryBindings, type Statement } from "bun:sqlite";
import { mkdir } from "node:fs/promises";
import { dirname } from "node:path";
import type { SqliteDatabase, SqliteExecutor, SqliteValue } from "@earendil-works/chord/sqlite";
import { SqliteStorage, type SqliteStorageOptions } from "@earendil-works/pi-durable/storage/sqlite";

const DEFAULT_WAL_AUTO_CHECKPOINT_PAGES = 1_000;
const DEFAULT_BUSY_TIMEOUT_MS = 5_000;
const STATEMENT_CACHE_LIMIT = 256;
const noop = () => {};

class SerialOperationQueue {
  private tail: Promise<void> = Promise.resolve();
  private pending = 0;

  run<T>(operation: () => T): Promise<T> {
    if (this.pending > 0) return this.enqueue(operation);
    try {
      return Promise.resolve(operation());
    } catch (error) {
      return Promise.reject(error);
    }
  }

  runAsync<T>(operation: () => Promise<T>): Promise<T> {
    if (this.pending > 0) return this.enqueue(operation);
    this.pending += 1;
    let releaseBarrier!: () => void;
    const barrier = new Promise<void>((resolve) => {
      releaseBarrier = resolve;
    });
    this.tail = barrier;
    let started: Promise<T>;
    try {
      started = operation();
    } catch (error) {
      started = Promise.reject(error);
    }
    return started.finally(() => {
      this.pending -= 1;
      releaseBarrier();
    });
  }

  private enqueue<T>(operation: () => T | Promise<T>): Promise<T> {
    this.pending += 1;
    const settled = this.tail.then(operation).finally(() => {
      this.pending -= 1;
    });
    this.tail = settled.then(noop, noop);
    return settled;
  }
}

abstract class BaseBunSqliteExecutor implements SqliteExecutor {
  protected readonly database: Database;
  protected readonly statements: Map<string, Statement>;

  constructor(database: Database, statements: Map<string, Statement>) {
    this.database = database;
    this.statements = statements;
  }

  protected abstract runOperation<T>(operation: () => T): Promise<T>;

  exec(sql: string): Promise<void> {
    return this.runOperation(() => {
      this.database.exec(sql);
    });
  }

  run(sql: string, ...params: SqliteValue[]): Promise<void> {
    return this.runOperation(() => {
      this.statement(sql).run(...(params as SQLQueryBindings[]));
    });
  }

  runCounted(sql: string, ...params: SqliteValue[]): Promise<number> {
    return this.runOperation(() => {
      const result = this.statement(sql).run(...(params as SQLQueryBindings[]));
      return Number(result.changes);
    });
  }

  get<T extends object>(sql: string, ...params: SqliteValue[]): Promise<T | undefined> {
    return this.runOperation(() => {
      // bun:sqlite returns `null` when no row matches; Chord's SqliteExecutor expects `undefined`.
      const row = this.statement(sql).get(...(params as SQLQueryBindings[])) as T | null | undefined;
      return row ?? undefined;
    });
  }

  all<T extends object>(sql: string, ...params: SqliteValue[]): Promise<T[]> {
    return this.runOperation(() => {
      return this.statement(sql).all(...(params as SQLQueryBindings[])) as T[];
    });
  }

  protected statement(sql: string): Statement {
    let stmt = this.statements.get(sql);
    if (stmt !== undefined) {
      if (this.statements.size > STATEMENT_CACHE_LIMIT / 2) {
        this.statements.delete(sql);
        this.statements.set(sql, stmt);
      }
      return stmt;
    }
    stmt = this.database.prepare(sql);
    this.statements.set(sql, stmt);
    if (this.statements.size > STATEMENT_CACHE_LIMIT) {
      const oldest = this.statements.keys().next().value;
      if (oldest !== undefined) {
        const evicted = this.statements.get(oldest);
        this.statements.delete(oldest);
        evicted?.finalize();
      }
    }
    return stmt;
  }
}

class BunSqliteTransaction extends BaseBunSqliteExecutor {
  private readonly scope: { active: boolean };

  constructor(database: Database, statements: Map<string, Statement>, scope: { active: boolean }) {
    super(database, statements);
    this.scope = scope;
  }

  protected override async runOperation<T>(operation: () => T): Promise<T> {
    if (!this.scope.active) {
      throw new Error("SQLite transaction handle is no longer active");
    }
    return operation();
  }
}

export class BunSqliteDatabase extends BaseBunSqliteExecutor implements SqliteDatabase {
  private readonly access = new SerialOperationQueue();
  private closed = false;

  constructor(database: Database) {
    super(database, new Map());
  }

  protected override runOperation<T>(operation: () => T): Promise<T> {
    return this.access.run(operation);
  }

  transaction<T>(callback: (transaction: SqliteExecutor) => Promise<T>): Promise<T> {
    return this.access.runAsync(async () => {
      this.database.exec("BEGIN IMMEDIATE");
      const scope = { active: true };
      try {
        const result = await callback(
          new BunSqliteTransaction(this.database, this.statements, scope),
        );
        scope.active = false;
        this.database.exec("COMMIT");
        return result;
      } catch (error) {
        scope.active = false;
        try {
          this.database.exec("ROLLBACK");
        } catch (rollbackError) {
          throw new AggregateError(
            [error, rollbackError],
            "SQLite transaction failed and rollback failed",
          );
        }
        throw error;
      }
    });
  }

  close(): Promise<void> {
    return this.access.run(() => {
      if (this.closed) return;
      this.closed = true;
      for (const stmt of this.statements.values()) {
        try {
          stmt.finalize();
        } catch {
          // ignore finalize errors on close
        }
      }
      this.statements.clear();
      try {
        this.database.exec("PRAGMA wal_checkpoint(TRUNCATE)");
      } catch {
        // ignore checkpoint errors for in-memory or temporary DBs
      } finally {
        (this.database as unknown as { clearQueryCache?: () => void }).clearQueryCache?.();
        this.database.close(false);
      }
    });
  }
}

export interface OpenBunSqliteOptions extends SqliteStorageOptions {
  busyTimeoutMs?: number;
  walAutoCheckpointPages?: number;
}

export async function openBunSqliteDatabase(
  dbPath: string,
  options: OpenBunSqliteOptions = {},
): Promise<BunSqliteDatabase> {
  if (dbPath !== ":memory:") {
    await mkdir(dirname(dbPath), { recursive: true });
  }
  const db = new Database(dbPath, { create: true, readwrite: true });
  const adapter = new BunSqliteDatabase(db);
  const busyTimeout = options.busyTimeoutMs ?? DEFAULT_BUSY_TIMEOUT_MS;
  const checkpointPages = options.walAutoCheckpointPages ?? DEFAULT_WAL_AUTO_CHECKPOINT_PAGES;
  try {
    await adapter.exec(`PRAGMA busy_timeout = ${busyTimeout}`);
    if (dbPath !== ":memory:") {
      await adapter.exec("PRAGMA journal_mode = WAL");
      await adapter.exec("PRAGMA synchronous = NORMAL");
      await adapter.exec(`PRAGMA wal_autocheckpoint = ${checkpointPages}`);
    }
    return adapter;
  } catch (error) {
    await adapter.close().catch(noop);
    throw error;
  }
}

export async function openBunSqliteStorage(
  dbPath: string,
  options: OpenBunSqliteOptions = {},
): Promise<{ storage: SqliteStorage; database: BunSqliteDatabase }> {
  const database = await openBunSqliteDatabase(dbPath, options);
  const storage = await SqliteStorage.open(database, { prefix: options.prefix });
  return { storage, database };
}
