# Chapter 4: Models and Queries

**Goal:** By the end of this chapter, you will have `Todo` and `NewTodo` model
structs, working CRUD operations (create, list, get-by-ID), and a `/todos`
page that displays todos from the database.

---

## Sections

### Defining the `Todo` Model

Creating `src/models.rs` with the `Todo` struct. Diesel derives:
`Queryable`, `Selectable`, `Serialize`. Mapping struct fields to database
columns with `#[diesel(table_name = todos)]`.

### The `NewTodo` Insertable

A separate struct for inserts: `Insertable` and `Deserialize`. Why Diesel
uses different types for reading vs. writing.

### The `Db` Extractor

How `Db` works: it pulls an async Postgres connection from the pool managed
by `AppState`. Using `&mut *db` to get a mutable reference for queries.

### Listing Todos

Writing the list query through the repository:
`repo.query().order(Todo::created_at.desc()).load()`. Chapter 3 shows why the
repository, and not raw `todos::table`, runs the query. Wiring it into the
`/todos` GET handler.

### Creating a Todo

Handling form submissions with `Form<NewTodo>`. Inserting into the database
with `diesel::insert_into`. Redirecting back to the list after creation.

### Fetching a Single Todo

Adding `GET /todos/{id}` with `.find()` and `.first()`. Using
`AutumnError::not_found` for missing records.

### Adding Dependencies

Updating `Cargo.toml` with `diesel`, `diesel-async`, and `serde`. Dates and times come from `autumn_web::time`, so there is no date crate to add.

### Checkpoint

Expected project state with models, queries, and database-backed routes.

---

> **Not written yet.** This chapter's narrative doesn't exist yet. For the
> actual `Todo`/`NewTodo` models and CRUD handlers this chapter's goal
> describes, see
> [`examples/todo-app/src/models.rs`](../../../examples/todo-app/src/models.rs)
> and
> [`examples/todo-app/src/routes/todos.rs`](../../../examples/todo-app/src/routes/todos.rs)
> — that's the reference implementation this tutorial builds toward. The
> Getting Started guide's
> ["Define a model"](../getting-started.md#define-a-model) section defines
> the same `Todo`/`NewTodo` structs, though its
> ["Query the database"](../getting-started.md#query-the-database) section
> returns JSON rather than the HTML `/todos` page this chapter's goal
> describes. Continue to
> [Chapter 5 — HTML Templates with Maud](05-templates.md) once yours compiles.

---

Previous: [Chapter 3 — Database Setup](03-database.md) | Next: [Chapter 5 — HTML Templates with Maud](05-templates.md)
