import { useState } from "react";
import {
  ArrowRight,
  ChevronDown,
  ChevronRight,
  Database,
  RefreshCw,
  Search,
} from "lucide-react";
import type { ConnectionSchema, SchemaTable } from "./schema";

const PAGE = 100;

function Table({ table }: { table: SchemaTable }) {
  const [open, setOpen] = useState(false);
  const [limit, setLimit] = useState(PAGE);
  return (
    <div className="schema-table">
      <button
        type="button"
        className="schema-table-head"
        aria-expanded={open}
        onClick={() => setOpen(!open)}
      >
        <span className="tree-caret" aria-hidden="true">
          {open ? (
            <ChevronDown size={13} strokeWidth={1.75} />
          ) : (
            <ChevronRight size={13} strokeWidth={1.75} />
          )}
        </span>
        <span className="schema-table-name">
          {table.schema}.{table.name}
        </span>
        <span className="schema-count">{table.columns.length}</span>
      </button>
      {open && (
        <ul className="schema-cols">
          {table.columns.slice(0, limit).map((column) => (
            <li key={column.name}>
              <div className="schema-col">
                <span className="schema-col-name">{column.name}</span>
                {column.primaryKey && <strong className="pk-badge">PK</strong>}
                <code className="col-type">{column.dataType || "untyped"}</code>
              </div>
              {column.references.map((key, index) => (
                <div className="fk-ref" key={index}>
                  <ArrowRight size={11} strokeWidth={1.75} aria-hidden="true" />
                  <span>
                    {key.schema}.{key.table}.{key.column}
                  </span>
                </div>
              ))}
            </li>
          ))}
          {limit < table.columns.length && (
            <li>
              <button
                type="button"
                className="schema-more"
                onClick={() => setLimit(limit + PAGE)}
              >
                More columns
              </button>
            </li>
          )}
        </ul>
      )}
    </div>
  );
}

export function SchemaPanel({
  name,
  schema,
  loading,
  error,
  onRefresh,
}: {
  name?: string;
  schema?: ConnectionSchema;
  loading: boolean;
  error?: string;
  onRefresh: () => void;
}) {
  const [filter, setFilter] = useState("");
  const [limit, setLimit] = useState(PAGE);
  const tables =
    schema?.tables.filter((table) =>
      `${table.schema}.${table.name}`
        .toLowerCase()
        .includes(filter.toLowerCase()),
    ) ?? [];
  return (
    <section
      className="schema-panel"
      aria-label="Connection schema"
    >
      {!name ? (
        <div className="schema-empty">
          <p className="schema-empty-title">No connection attached</p>
          <p>
            Open a SQL script or add a <code>codingpad:</code> header to attach
            a connection and explore its tables and columns.
          </p>
        </div>
      ) : (
        <>
          <div className="schema-conn-bar">
            <Database size={14} strokeWidth={1.75} aria-hidden="true" />
            <strong className="schema-name" title={name}>
              {name}
            </strong>
            <button
              type="button"
              className="schema-refresh"
              disabled={!name || loading}
              title="Refresh schema"
              onClick={onRefresh}
            >
              <RefreshCw size={12.5} strokeWidth={1.75} aria-hidden="true" />
              <span>Refresh schema</span>
            </button>
          </div>
          {loading && (
            <p className="tree-status" role="status">
              Loading schema…
            </p>
          )}
          {error && (
            <p className="tree-error" role="alert">
              {error}
              {schema && " Showing the last loaded schema."}
            </p>
          )}
          <div className="sidebar-search schema-filter">
            <Search size={13.5} strokeWidth={1.75} aria-hidden="true" />
            <input
              type="search"
              aria-label="Filter tables"
              placeholder="Filter tables…"
              value={filter}
              onChange={(event) => {
                setFilter(event.target.value);
                setLimit(PAGE);
              }}
            />
          </div>
          {schema && (
            <p className="tree-status">
              {tables.length} tables and views
            </p>
          )}
          <div className="schema-tables">
            {tables.slice(0, limit).map((table) => (
              <Table
                key={JSON.stringify([table.schema, table.name])}
                table={table}
              />
            ))}
            {tables.length > limit && (
              <button
                type="button"
                className="schema-more"
                onClick={() => setLimit(limit + PAGE)}
              >
                More tables
              </button>
            )}
          </div>
        </>
      )}
    </section>
  );
}
