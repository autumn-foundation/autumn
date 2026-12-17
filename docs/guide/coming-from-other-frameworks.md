# Coming From Other Frameworks

If you think in Spring Boot, Django, Rails, or Go's `net/http` stack, this
guide maps the concepts you already know to their Autumn equivalents. Same
ideas, different syntax. Laravel and Phoenix appear in the
[feature map](#cross-framework-feature-map) at the end.

---

## The 30-Second Version

| You know...          | In Autumn it's...                                                   |
|----------------------|---------------------------------------------------------------------|
| Controller / handler | A module of `async fn`s marked `#[get]` / `#[post]` / ...           |
| Service / Bean       | `#[service]` trait                                                  |
| Repository / DAO     | `#[repository(Model)]` trait                                        |
| Model / Entity       | `#[model]` struct                                                   |
| Dependency injection | Axum extractors (auto-wired from handler params)                    |
| `application.yml`    | `autumn.toml` (+ `[profile.<name>]` sections) and `AUTUMN_*` env vars |
| Migrations           | `autumn generate migration` / `autumn schema diff`, then `autumn migrate` |
| Middleware / Filter  | Tower layers, `.scoped(...)`, and `#[intercept]`                    |
| Template engine      | Maud (compile-time HTML macros)                                     |
| ORM queries          | Diesel query builder, or the generated repository methods           |
| Scaffolding          | `autumn generate scaffold Post title:String body:Text`              |

---

## Coming From Spring Boot

### Controllers

**Spring Boot:**

```java
@RestController
@RequestMapping("/api/posts")
public class PostController {
    @Autowired
    private PostService postService;

    @GetMapping
    public List<Post> list() {
        return postService.findAll();
    }

    @GetMapping("/{id}")
    public Post getById(@PathVariable Long id) {
        return postService.findById(id)
            .orElseThrow(() -> new ResponseStatusException(HttpStatus.NOT_FOUND));
    }

    @PostMapping
    @ResponseStatus(HttpStatus.CREATED)
    public Post create(@Valid @RequestBody NewPostDto dto) {
        return postService.create(dto);
    }
}
```

**Autumn:**

```rust
use autumn_web::prelude::*;

// No controller class -- just functions in a module (e.g., src/routes/posts.rs)

#[get("/api/posts")]
async fn list(repo: PgPostRepository) -> AutumnResult<Json<Vec<Post>>> {
    Ok(Json(repo.find_all().await?))
}

#[get("/api/posts/{id}")]
async fn get_by_id(Path(id): Path<i64>, repo: PgPostRepository) -> AutumnResult<Json<Post>> {
    // find_by_id returns Option<Post>, like Spring Data's Optional<Post>.
    let post = repo
        .find_by_id(id)
        .await?
        .ok_or_else(|| AutumnError::not_found_msg("post not found"))?;
    Ok(Json(post))
}

// `#[model]` generates `NewPost`. Give it a level with an impl of
// `SubmitAuthority`. See the forms guide, "Who may submit an input".
#[post("/api/posts")]
#[secured]
async fn create(
    repo: PgPostRepository,
    Valid(Json(dto)): Valid<Json<NewPost>>,
) -> AutumnResult<Json<Post>> {
    Ok(Json(repo.save(&dto).await?))
}
```

Key differences:
- No class, no `@Autowired`. Dependencies are handler parameters -- Autumn
  extracts them automatically.
- Validation via `Valid<Json<T>>` instead of `@Valid @RequestBody`. A failed
  check answers `422` with field-level errors. `T` also declares who may
  submit it, and a route with a weaker guard does not compile.
- `.ok_or_else(...)?` plays the role of `.orElseThrow(...)`: errors are
  returned through `?` and `AutumnResult`, not thrown.

### Services and Dependency Injection

**Spring Boot:**

```java
@Service
public class OrderService {
    @Autowired private OrderRepository orderRepo;
    @Autowired private InventoryService inventory;

    public Order placeOrder(OrderRequest req) {
        Order order = orderRepo.save(new Order(req));
        inventory.reserve(order.getId());
        return order;
    }
}
```

**Autumn:**

```rust
#[service]
pub trait OrderService {
    fn deps(order_repo: PgOrderRepository, inventory: InventoryServiceImpl);
    async fn place_order(&self, req: OrderRequest) -> AutumnResult<Order>;
}

impl OrderServiceImpl {
    pub async fn place_order(&self, req: OrderRequest) -> AutumnResult<Order> {
        let order = self.order_repo.save(&req.into()).await?;
        self.inventory.reserve(order.id).await?;
        Ok(order)
    }
}

// In a handler -- just add it as a parameter:
#[post("/orders")]
async fn create_order(svc: OrderServiceImpl, Json(req): Json<OrderRequest>)
    -> AutumnResult<Json<Order>>
{
    Ok(Json(svc.place_order(req).await?))
}
```

Spring's `@Autowired` scans the classpath and creates beans at startup.
Autumn's approach is per-request extraction: each handler parameter is
resolved from the request and app state. No startup scanning, no bean
lifecycle, no circular dependency issues.

### Repositories

**Spring Data JPA:**

```java
@Repository
public interface PostRepository extends JpaRepository<Post, Long> {
    List<Post> findByPublished(boolean published);
    long countByAuthorId(Long authorId);
}
```

**Autumn:**

```rust
#[repository(Post)]
pub trait PostRepository {
    fn find_by_published(published: bool) -> Vec<Post>;
    fn count_by_author_id(author_id: i64) -> i64;
}
```

This is the closest 1:1 mapping in the framework. Autumn parses method names
the same way Spring Data does: `find_by_X_and_Y`, `count_by_X`, `exists_by_X`,
`delete_by_X`. It generates the SQL queries at compile time via Diesel. The
generated `PgPostRepository` also carries the `JpaRepository` basics:
`find_all`, `find_by_id`, `save`, `update`, `delete_by_id`, `count`,
`paginate`, and `cursor_page`. See [Repositories](repositories.md).

Like Spring Data REST, one attribute argument also generates JSON CRUD
endpoints: `#[repository(Post, api = "/api/posts")]`. See
[Coming From Rails: resources](#controllers-and-routes) below.

### Configuration and Profiles

**Spring Boot:**

```yaml
# application.yml
spring:
  profiles:
    active: dev
  datasource:
    url: jdbc:postgresql://localhost/mydb
server:
  port: 8080
```

**Autumn:**

```toml
# autumn.toml
[server]
port = 8080

[database]
url = "postgres://localhost/mydb"

[profile.prod.server]
host = "0.0.0.0"
```

| Spring                                  | Autumn                                         |
|-----------------------------------------|------------------------------------------------|
| `application.yml`                       | `autumn.toml`                                  |
| `application-dev.yml`                   | `[profile.dev]` sections in `autumn.toml`      |
| `application-prod.yml`                  | `[profile.prod]` sections in `autumn.toml`     |
| `SPRING_DATASOURCE_URL`                 | `AUTUMN_DATABASE__URL`                         |
| `@Value("${server.port}")`              | `config.server.port`                           |
| `spring.profiles.active`                | `AUTUMN_ENV`, `--profile`, or auto-detect      |
| `spring-dotenv`                         | `.env` auto-loaded in `dev` and `test`         |

Profile smart defaults are built in. Dev gives you pretty logging, permissive
CORS, and fast shutdown. Prod gives you JSON logging, strict CORS, and HSTS.
No `[profile.dev]` section is required for the common case. A separate
`autumn-{profile}.toml` file still loads, and `AUTUMN_PROFILE` still selects a
profile, but both are legacy spellings.

### Security

**Spring Security:**

```java
@PreAuthorize("hasRole('ADMIN')")
@GetMapping("/admin")
public String adminPanel() { return "welcome"; }
```

**Autumn:**

```rust
#[get("/admin")]
#[secured("admin")]
async fn admin_panel() -> &'static str {
    "welcome"
}
```

Where Spring Security gives you a `formLogin()` you configure, Autumn
generates one you own: `autumn generate auth User` writes the signup, login,
logout, password-reset, remember-me, and lockout handlers into your
`src/routes/`. See [Authentication](authentication.md).

### Record-level authorization

Spring Security's `@PreAuthorize` / `@PostAuthorize`, Rails Pundit,
Phoenix Bodyguard, Django `has_object_permission`, and Rails
`before_action` all answer the same question: "is this user allowed to
act on *this specific record*?" Autumn's `Policy` trait + `#[authorize]`
macro is the trait-plugin idiom for the same surface.

| Framework            | Record-level authz idiom                                                  | Autumn equivalent                                                                       |
|----------------------|---------------------------------------------------------------------------|-----------------------------------------------------------------------------------------|
| Spring               | `@PreAuthorize("...")` / `@PostAuthorize`                                 | `#[authorize("update", resource = Post)]`                                               |
| Rails                | `Pundit` — `authorize @post`, `policy_scope(Post)`, `before_action`       | `#[authorize(...)]` + `Scope` trait + `Policy::register_*`                              |
| Phoenix              | `Bodyguard.permit(MyApp.Blog, :update_post, user, post)`                  | `autumn_web::authorization::authorize::<Post>(...)` (inline) or `#[authorize]`          |
| Django               | `has_object_permission` (DRF) / `django-guardian`                         | `Policy::can_show / can_update / can_delete`                                            |
| Go / Loco.rs / axum / actix-web / rocket | Hand-rolled `if record.AuthorID != userID` everywhere | Single `Policy<R>` impl + `.policy::<R, _>(...)` registration                           |

`autumn generate policy Post` writes the `Policy`/`Scope` pair for an existing
model and registers it. See [`docs/guide/authorization.md`](./authorization.md)
for the full walkthrough including scope queries, `[security]
forbidden_response`, and the reddit-clone migration.

### Actuator

Both frameworks provide actuator endpoints out of the box:

| Spring Actuator            | Autumn Actuator          |
|----------------------------|--------------------------|
| `/actuator/health`         | `/actuator/health`       |
| `/actuator/info`           | `/actuator/info`         |
| `/actuator/metrics`        | `/actuator/metrics`      |
| `/actuator/prometheus`     | `/actuator/prometheus`   |
| `/actuator/env`            | `/actuator/env`          |
| `/actuator/configprops`    | `/actuator/configprops`  |
| `/actuator/loggers`        | `/actuator/loggers`      |
| `/actuator/scheduledtasks` | `/actuator/tasks`        |

<!-- route-surface-allow: /actuator/scheduledtasks — Spring Boot's name, shown
     in the left column for comparison; Autumn's equivalent endpoint is
     /actuator/tasks -->

The last row is the one name that changes, and the body changes with it.
Autumn serves scheduled tasks at `/actuator/tasks`, and its `scheduled_tasks`
is an object **keyed by task name** rather than the per-trigger-type lists
(`cron`, `fixedDelay`, `fixedRate`, `custom`) Spring groups its tasks into, so
a monitoring parser ported from Spring needs adapting — see
[Multi-Replica Scheduled Tasks](scheduled-multi-replica.md) for a full
response body.

As in Spring Boot, the endpoints that expose internals are not on by default.
`/actuator/env`, `/actuator/configprops`, `/actuator/loggers`,
`/actuator/tasks`, and `/actuator/jobs` are mounted only when `[actuator]
sensitive = true`, so a `404` there means the profile has not enabled them
rather than that you have the path wrong.

Like Spring Boot's `loggers` actuator endpoint, Autumn's logger levels reload
live: `PUT /actuator/loggers/{name}` changes the running `tracing` subscriber,
no restart required — see [Change log levels at
runtime](logging-pii.md#change-log-levels-at-runtime-without-a-restart) for the
request and response shapes and the sensitive-mode requirement. And just as
`/actuator/info` surfaces git/build info, Autumn's `/actuator/info` carries a
`BuildProvenance` (git SHA plus build metadata) via `build_provenance()`.

### Tests

`TestApp` is the `@SpringBootTest` equivalent: it boots the fully wired app
in-process, with the `test` profile. `TestClient` is `MockMvc`, and `TestDb`
is `@Testcontainers` with a Postgres container. A `TestApp` has no database
until you hand it one with `.with_db(...)`, so a route that extracts a
repository needs it. `TestDb` comes from the `test-support` feature, as a
dev-dependency (with the `sqlite` feature, it is a SQLite file instead of a
container):

```toml
[dev-dependencies]
autumn-web = { version = "0.12", features = ["test-support"] }
```

```rust
use autumn_web::migrate::{EmbeddedMigrations, embed_migrations};
use autumn_web::prelude::*;
use autumn_web::test::{TestApp, TestDb};

const MIGRATIONS: EmbeddedMigrations = embed_migrations!();

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn lists_posts() {
    // A database of its own, copied from a migrated template.
    let db = TestDb::isolated(&MIGRATIONS).await;
    let client = TestApp::new().routes(routes![list]).with_isolated_db(db).build();
    client.get("/api/posts").send().await.assert_ok();
}
```

See [Testing](testing.md).

---

## Coming From Django

### Views / URL routing

**Django:**

```python
# urls.py
urlpatterns = [
    path('posts/', views.list_posts),
    path('posts/<int:pk>/', views.get_post),
]

# views.py
def list_posts(request):
    posts = Post.objects.all()
    return JsonResponse({'posts': list(posts.values())})

def get_post(request, pk):
    post = get_object_or_404(Post, pk=pk)
    return JsonResponse(model_to_dict(post))
```

**Autumn:**

```rust
// Route registration -- similar to urls.py
autumn_web::app()
    .routes(routes![list_posts, get_post])
    .run()
    .await;

// Handlers -- similar to views.py
#[get("/posts")]
async fn list_posts(mut db: Db) -> AutumnResult<Json<Vec<Post>>> {
    let posts = posts::table.load(&mut *db).await?;
    Ok(Json(posts))
}

#[get("/posts/{id}")]
async fn get_post(Path(id): Path<i64>, mut db: Db) -> AutumnResult<Json<Post>> {
    let post = posts::table.find(id).first(&mut *db).await
        .map_err(AutumnError::not_found)?;  // like get_object_or_404
    Ok(Json(post))
}
```

A DRF `ModelViewSet` maps to `#[repository(Post, api = "/api/posts")]`, which
generates the list / retrieve / create / update / destroy handlers (and their
OpenAPI schemas) for you to register. See
[Coming From Rails: resources](#controllers-and-routes) below.

### Models and Migrations

**Django:**

```python
class Post(models.Model):
    title = models.CharField(max_length=200)
    body = models.TextField()
    published = models.BooleanField(default=False)
    created_at = models.DateTimeField(auto_now_add=True)
```

**Autumn:**

```rust
#[model]
pub struct Post {
    #[id]
    pub id: i64,
    pub title: String,
    pub body: String,
    #[default]
    pub published: bool,
    #[default]
    pub created_at: autumn_web::time::civil::DateTime,
}
```

| Django                   | Autumn                                |
|--------------------------|---------------------------------------|
| `python manage.py makemigrations` | `autumn schema diff --write-migration` (a `#[model(managed)]` model) or `autumn generate migration` |
| `python manage.py migrate` | `autumn migrate` (dev also migrates at startup) |
| `python manage.py shell` | `autumn console` (or `autumn console --repl`) |
| `Model.objects.all()`   | `repo.find_all().await` or `posts::table.load(&mut *db).await` |
| `Model.objects.filter()` | `repo.find_by_published(true)` or `posts::table.filter(...).load()` |
| `Model.objects.get(pk=1)` | `repo.find_by_id(1).await?` → `Option<Post>` |
| `get_object_or_404()`   | `.ok_or_else(\|\| AutumnError::not_found_msg("..."))?` |
| `model.save()`          | `repo.save(&new_post)` / `repo.update(id, &changes)` |
| `ModelSerializer`       | `#[derive(Serialize, Deserialize)]` (via serde) |
| `.iterator()` / chunking | `repo.find_each(500)` / `repo.find_in_batches(1000)` (keyset) |
| `get_or_create()`       | `repo.find_or_create_by_slug(slug, &new_post).await` → `(Model, bool)` |
| `.values(...).annotate(Count(...))` | `repo.count_grouped_by_<col>().load().await` |

`find_each` / `find_in_batches` stream rows in keyset (PK cursor) batches --
the Django `.iterator()` / chunking pattern without loading everything into
memory. `find_or_create_by_<field>` is the race-safe `get_or_create()`
equivalent, returning `(Model, created)`. Grouped aggregates
(`count_grouped_by_x`, `sum_y_grouped_by_x`, plus avg/min/max) map to
`.values(...).annotate(Count/Sum)` and return a builder with `.filter_eq`,
`.filter_range`, and `.bucket`.

Autumn has both of the migration workflows Django users meet:

- **Generated from the model**, like `makemigrations`. Mark a model
  `#[model(managed)]`, edit its fields, and `autumn schema diff
  --write-migration` writes the migration and the `src/schema.rs` block from a
  checked-in snapshot. This workflow is still marked experimental. See
  [Declarative Schema](declarative-schema.md).
- **Written by hand**, the default for a plain `#[model]`.
  `autumn generate migration AddPublishedToPosts published:bool` infers the
  `ALTER TABLE` from the name; any other name gives you an empty
  `up.sql`/`down.sql` pair to fill in. See [Migrations](migrations.md).

### Settings

**Django:**

```python
# settings.py
DATABASES = {
    'default': {
        'ENGINE': 'django.db.backends.postgresql',
        'NAME': 'mydb',
    }
}
DEBUG = True
```

**Autumn:**

```toml
# autumn.toml
[database]
url = "postgres://localhost/mydb"

[log]
level = "debug"
```

| Django                          | Autumn                           |
|---------------------------------|----------------------------------|
| `settings.py`                   | `autumn.toml`                    |
| `settings_dev.py`               | `[profile.dev]` sections in `autumn.toml` |
| `DJANGO_SETTINGS_MODULE`        | `AUTUMN_ENV`                     |
| `os.environ.get('DB_URL')`      | `AUTUMN_DATABASE__URL`           |
| `DEBUG = True`                  | Auto (`dev` profile in debug builds) |
| Middleware list in `settings.py` | Tower layers, `#[intercept]`    |

Where Django reaches for `django-environ` or `python-dotenv`, Autumn
auto-loads a `.env` file in the `dev` and `test` profiles (real OS env always
wins), and `autumn new` scaffolds a `.env.example` to document the keys your
app expects.

### Templates

**Django:**

```html
{% extends "base.html" %}
{% block content %}
  <h1>{{ post.title }}</h1>
  <p>{{ post.body }}</p>
{% endblock %}
```

**Autumn (Maud):**

```rust
fn layout(title: &str, content: Markup) -> Markup {
    html! {
        html { head { title { (title) } } body { (content) } }
    }
}

#[get("/posts/{id}")]
async fn show_post(Path(id): Path<i64>, mut db: Db) -> AutumnResult<Markup> {
    let post = posts::table.find(id).first(&mut *db).await
        .map_err(AutumnError::not_found)?;
    Ok(layout(&post.title, html! {
        h1 { (&post.title) }
        p { (&post.body) }
    }))
}
```

Maud templates are Rust code -- compile-time checked, no template file
mismatches, and full IDE support. The tradeoff: no separate template files
(designers can't edit them independently). Where Django forms render with
`{{ form }}`, Autumn's [form helpers](forms.md) render fields and inline
errors from a changeset.

---

## Coming From Rails

### Controllers and Routes

**Rails:**

```ruby
# config/routes.rb
resources :posts

# app/controllers/posts_controller.rb
class PostsController < ApplicationController
  def index
    @posts = Post.all
    render json: @posts
  end

  def show
    @post = Post.find(params[:id])
    render json: @post
  end

  def create
    @post = Post.create!(post_params)
    render json: @post, status: :created
  end

  private
  def post_params
    params.require(:post).permit(:title, :body)
  end
end
```

**Autumn:**

```rust
// src/routes/posts.rs

#[get("/posts")]
async fn index(repo: PgPostRepository) -> AutumnResult<Json<Vec<Post>>> {
    Ok(Json(repo.find_all().await?))
}

#[get("/posts/{id}")]
async fn show(Path(id): Path<i64>, repo: PgPostRepository) -> AutumnResult<Json<Post>> {
    let post = repo
        .find_by_id(id)
        .await?
        .ok_or_else(|| AutumnError::not_found_msg("post not found"))?; // Post.find → 404
    Ok(Json(post))
}

// `#[model]` generates `NewPost`. Give it a level with an impl of
// `SubmitAuthority`. See the forms guide, "Who may submit an input".
#[post("/posts")]
#[secured]
async fn create(
    repo: PgPostRepository,
    Valid(Json(params)): Valid<Json<NewPost>>,
) -> AutumnResult<Json<Post>> {
    Ok(Json(repo.save(&params).await?))
}

// In main.rs
autumn_web::app()
    .routes(routes![posts::index, posts::show, posts::create])
    .run()
    .await;
```

`NewPost` plays the part of strong parameters: it holds only the columns a
caller may set, and `#[model]` generates it for you.

There is no `resources :posts` line, but two things cover what it gives you:

- **`autumn generate scaffold Post title:String body:Text`** is
  `rails generate scaffold`: model, migration, repository, the HTML
  index/show/new/edit routes, a smoke test, and their `routes![]` registration.
  See [Code Generators](generators.md).
- **`#[repository(Post, api = "/api/posts")]`** generates the JSON CRUD
  handlers (`post_api_list`, `post_api_get`, `post_api_create`,
  `post_api_update`, `post_api_delete`). You list the ones you want in
  `routes![]`; mount the mutating ones after you add a
  [policy](authorization.md).

For the view side, `form_for(&changeset, "/posts", "post").csrf(tok).render()`
mirrors Rails' `form_for` / `form_with` -- a changeset-backed form builder that
renders fields (and errors) bound to your model.

### Active Record vs. Diesel

| Rails (Active Record)        | Autumn (Diesel)                          |
|------------------------------|------------------------------------------|
| `Post.all`                   | `posts::table.load(&mut *db).await`      |
| `Post.find(1)`              | `posts::table.find(1).first(&mut *db).await` |
| `Post.where(published: true)` | `posts::table.filter(posts::published.eq(true))` |
| `Post.create!(attrs)`       | `diesel::insert_into(posts::table).values(&new_post)` |
| `post.update!(title: "new")` | `diesel::update(posts::table.find(id)).set(...)` |
| `post.destroy`              | `diesel::delete(posts::table.find(id))` |
| `Post.count`                | `posts::table.count().get_result(&mut *db)` |
| `Post.find_each` / `find_in_batches` | `repo.find_each(500)` / `repo.find_in_batches(1000)` (exact namesakes) |
| `Post.find_or_create_by(...)` | `repo.find_or_create_by_slug(slug, &new_post).await` → `(Model, bool)` |
| `Post.group(:x).count` / `.sum` | `repo.count_grouped_by_x()` / `repo.sum_y_grouped_by_x()` |
| Callbacks (`before_save`)   | Mutation hooks (`#[repository(Post, hooks = MyHooks)]`) |
| AASM / Statesman            | `#[state_machine(transitions(...))]` on a `#[model]` field |
| `paper_trail`               | [Record version history](version-history.md) |
| `acts_as_paranoid`          | [Soft delete](soft-delete.md) |

Or use the `#[repository]` macro for a higher-level API:

```rust
repo.find_all().await           // Post.all
repo.find_by_id(1).await        // Post.find_by(id: 1) -- returns Option
repo.save(&new_post).await      // Post.create!(attrs)
repo.update(1, &changes).await  // post.update!(attrs)
repo.delete_by_id(1).await      // post.destroy
repo.count().await              // Post.count
```

A few of these are exact namesakes of Active Record: `find_each` and
`find_in_batches` batch by keyset (PK cursor) just like Rails, and
`find_or_create_by_<field>` is the race-safe twin of `find_or_create_by`
(returning `(Model, created)`). Grouped aggregates -- `count_grouped_by_x`,
`sum_y_grouped_by_x` -- stand in for `group(:x).count` / `.sum`.

### Migrations

**Rails:**

```bash
rails generate migration AddPublishedToPosts published:boolean
rails db:create
rails db:migrate
```

**Autumn:**

```bash
autumn generate migration AddPublishedToPosts published:bool
autumn db create
autumn migrate
```

As in Rails, an `AddXxxToYyy` or `RemoveXxxFromYyy` name fills in the
`ALTER TABLE` for you, and `autumn generate model` / `scaffold` write the
`CREATE TABLE`. Any other name gives you an empty `up.sql`/`down.sql` pair:
Autumn migrations are plain SQL rather than a Ruby DSL. `autumn migrate down`
is `rails db:rollback`. Migrations are embedded in the binary and run at
startup in `dev`, so there is no `db:migrate` step to forget locally.

### Before/After Filters

**Rails:**

```ruby
class ApplicationController < ActionController::Base
  before_action :authenticate_user!
end

class AdminController < ApplicationController
  before_action :require_admin
end
```

**Autumn:**

```rust
use autumn_web::auth::RequireAuth;

// Per-handler authorization
#[get("/admin")]
#[secured("admin")]
async fn admin_panel() -> &'static str { "welcome" }

// Per-group middleware: every route here is mounted under /admin and needs a
// signed-in session (`user_id` in the session).
#[get("/settings")]
async fn admin_settings() -> &'static str { "settings" }

autumn_web::app()
    .routes(routes![admin_panel])
    .scoped("/admin", RequireAuth::new("user_id"), routes![admin_settings])
    .run()
    .await;
```

### Background Jobs

**Rails (ActiveJob + sidekiq-cron):**

```ruby
class WelcomeEmailJob < ApplicationJob
  def perform(user_id)
    UserMailer.welcome(User.find(user_id)).deliver_now
  end
end

WelcomeEmailJob.perform_later(user.id)

# config/schedule.yml (sidekiq-cron): cleanup every day
```

**Autumn:**

```rust
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WelcomeEmailArgs {
    pub user_id: i64,
}

// Durable job with retries -- ActiveJob
#[job(name = "send_welcome_email", max_attempts = 6, backoff_ms = 500)]
async fn send_welcome_email(state: AppState, args: WelcomeEmailArgs) -> AutumnResult<()> {
    // send the mail
    Ok(())
}

// perform_later:
SendWelcomeEmailJob::enqueue(WelcomeEmailArgs { user_id: 42 }).await?;

// Recurring task -- sidekiq-cron / whenever
#[scheduled(every = "24h", name = "cleanup")]
async fn cleanup(state: AppState) -> AutumnResult<()> {
    use autumn_web::db::AsSqlTime as _;
    use autumn_web::time::{SignedDuration, ambient_civil_utc};

    let mut db = state.db().await?;
    let cutoff = ambient_civil_utc().saturating_sub(SignedDuration::from_hours(24 * 30));
    diesel::delete(posts::table.filter(posts::created_at.lt(cutoff.as_sql_time())))
        .execute(&mut *db)
        .await?;
    Ok(())
}

// Register in main:
autumn_web::app()
    .jobs(jobs![send_welcome_email])
    .tasks(tasks![cleanup])
    .run()
    .await;
```

No Redis is needed. The job backend is chosen in `[jobs]` (`local`,
`postgres`, `redis`, or `sqlite`); the `postgres` backend is the
Solid Queue / GoodJob shape, with workers on every replica claiming jobs with
`SKIP LOCKED`. `enqueue_in` and `enqueue_at` are `set(wait:)` and
`set(wait_until:)`. See [Background Jobs](jobs.md).

Testing enqueues feels familiar too: the test client's `assert_job_enqueued`
and `assert_job_enqueued_with(name, json)` mirror ActiveJob's
`assert_enqueued_with` (with `perform_enqueued_jobs().await` to drain them).
And where Rails 7.2 reaches for `rate_limit` (or rack-attack), Autumn's
`#[throttle(limit = 5, per = "1m", key = "ip")]` applies per-route rate
limiting -- placed outermost, above `#[get]` / `#[post]`.

For Temporal, Celery canvas, Sidekiq batches, Spring Batch, or Camunda-style
orchestration, use Autumn Harvest. Harvest is the companion workflow engine for
workflow history, long-running activities, timers, and singleton execution
across replicas. It depends on Autumn Web integration points, so it stays on its
own release train instead of being required by core web examples.

### Convention vs. Configuration

| Convention            | Rails                      | Autumn                        |
|-----------------------|----------------------------|-------------------------------|
| Table naming          | `Post` → `posts`           | `Post` → `posts` (same)      |
| Insert struct naming  | N/A (same model)           | `Post` → `NewPost`           |
| Update struct naming  | N/A (same model)           | `Post` → `UpdatePost`        |
| Repo struct naming    | N/A (Active Record)        | `Post` → `PgPostRepository`  |
| Service struct naming | N/A                        | `OrderService` → `OrderServiceImpl` |
| Config file           | `config/database.yml`      | `autumn.toml`                 |
| Profile config        | `config/environments/`     | `[profile.<name>]` in `autumn.toml` |

The CLI keeps the Rails muscle memory, too: `autumn test` (with `--reset`)
spins up an isolated test DB and runs the suite like `rails test` /
`rails db:test:prepare`, `autumn destroy` is the exact namesake of
`rails destroy` for reverting a generator, `autumn routes` is `rails routes`,
`autumn seed` is `rails db:seed`, `autumn generate auth User` is the
`rails generate authentication` of Rails 8, and `autumn i18n check` gives you
an i18n-tasks-style health report on missing and unused translation keys.

`autumn console` is the closest thing to `rails console` (and Django's
`manage.py shell`, Phoenix's `iex -S mix`) that Rust can honestly offer. There
is no stable `eval` in the language, so its default mode scaffolds
`src/bin/playground.rs` — pre-wired with the same config, database URL, and
pool your app resolves — and compiles and runs it on every invocation. You
edit a real Rust file with real types and real autocompletion; the command
owns the compile-and-run loop. `autumn console --repl` is a line-at-a-time
prompt for the read-only questions (`find_all`, `find_by_id`, `count`) that do
not deserve a compile. See the [data playground guide](console.md).

---

## Coming From Go

Go has no one dominant framework. A Go web service is usually assembled from
`net/http` (or chi, gin, echo), a SQL layer (`database/sql`, sqlx, sqlc,
pgx, GORM), a migration tool (golang-migrate, goose, Atlas), and a handful of
small libraries for config, jobs, and templates. Autumn is the opposite trade:
the whole stack in one framework, wired by convention, so most of the pieces
below are things you no longer pick. The table maps each piece to the part of
Autumn that replaces it.

| In Go you reach for...                                     | In Autumn it's...                                                  |
|------------------------------------------------------------|--------------------------------------------------------------------|
| `http.HandleFunc("GET /posts/{id}", ...)`, chi, gin, echo  | `#[get("/posts/{id}")]` + `routes![...]`                           |
| `r.PathValue("id")`, `chi.URLParam`, `c.Param`             | `Path(id): Path<i64>` (a non-number is rejected before your code)  |
| `json.NewDecoder(r.Body).Decode(&v)`, `c.ShouldBindJSON`   | `Json(v): Json<T>`                                                 |
| `go-playground/validator` struct tags                      | `#[validate(...)]` + `Valid<Json<T>>` (422 with field errors)      |
| `func(next http.Handler) http.Handler` middleware          | a `tower::Layer`: `.scoped(...)`, `#[intercept]`, or app-wide     |
| chi `r.Route("/admin", ...)` + `r.Use(...)`                 | `.scoped("/admin", layer, routes![...])`                           |
| `context.Context` deadline / cancellation                  | the request `Deadline` (`[server.timeouts]`, `timeout_ms = ...`)   |
| `database/sql`, sqlx, pgx                                  | Diesel through the `Db` extractor                                  |
| sqlc (SQL checked at build time)                           | Diesel's compile-time checked queries                              |
| GORM                                                       | `#[model]` + `#[repository]`                                       |
| golang-migrate, goose                                      | `autumn generate migration` + `autumn migrate`                     |
| Atlas (declarative schema)                                 | `autumn schema diff` on `#[model(managed)]`                        |
| `html/template`, templ                                     | Maud `html!` (templ is the closest: typed, compiled components)    |
| viper, envconfig, godotenv                                 | `autumn.toml`, `AUTUMN_*` env vars, `.env` in dev/test             |
| google/wire, uber-go/fx                                    | extractors + `#[service]` (`fn deps(...)`)                         |
| robfig/cron                                                | `#[scheduled(cron = "...")]` / `#[scheduled(every = "...")]`       |
| asynq, River, machinery                                    | `#[job]` (River is the closest: Postgres-backed)                   |
| Temporal                                                   | Autumn Harvest                                                     |
| `slog`, zap, zerolog                                       | `tracing`, configured by `[log]`                                   |
| hand-written `/healthz`, expvar, `promhttp`                | `/health`, `/actuator/metrics`, `/actuator/prometheus`             |
| `signal.NotifyContext` + `srv.Shutdown(ctx)`               | built in: drain, then `on_shutdown` hooks (`server.shutdown_timeout_secs`) |
| `httptest.NewRecorder`, `httptest.NewServer`               | `TestApp` + `TestClient`                                           |
| air, reflex                                                | `autumn dev`                                                       |
| `//go:embed migrations/*.sql`                              | migrations are embedded in the binary for you                      |

### A handler

**Go (`net/http`, Go 1.22+ patterns):**

```go
func getPost(w http.ResponseWriter, r *http.Request) {
    id, err := strconv.ParseInt(r.PathValue("id"), 10, 64)
    if err != nil {
        http.Error(w, "bad id", http.StatusBadRequest)
        return
    }
    post, err := store.FindPost(r.Context(), id)
    if errors.Is(err, sql.ErrNoRows) {
        http.Error(w, "post not found", http.StatusNotFound)
        return
    }
    if err != nil {
        http.Error(w, "internal error", http.StatusInternalServerError)
        return
    }
    w.Header().Set("Content-Type", "application/json")
    json.NewEncoder(w).Encode(post)
}

mux.HandleFunc("GET /posts/{id}", getPost)
```

**Autumn:**

```rust
#[get("/posts/{id}")]
async fn get_post(Path(id): Path<i64>, repo: PgPostRepository) -> AutumnResult<Json<Post>> {
    let post = repo
        .find_by_id(id)
        .await?
        .ok_or_else(|| AutumnError::not_found_msg("post not found"))?;
    Ok(Json(post))
}

autumn_web::app()
    .routes(routes![get_post])
    .run()
    .await;
```

What moved where:

- **Parsing** the path segment is the `Path<i64>` extractor's job. A bad id
  is a `400` before the handler runs.
- **`if err != nil { return }`** is `?`. Errors are still values, exactly as
  in Go. An `AutumnError` carries its HTTP status, so there is no
  `http.Error` call per branch. A database error becomes a `500`, and outside
  the `dev` profile its detail is redacted from the response body.
- **`r.Context()`** is not threaded by hand. The request deadline travels with
  the handler task, and the `Db` extractor and the outbound `Client` both stop
  at it. Once the deadline passes, the handler is not polled again, which is
  cancellation without a `ctx` parameter. Read the time left with `autumn_web::deadline::Deadline::current()`. See
  [Timeouts, Deadlines and Retry Budgets](timeouts-and-budgets.md).
- **Encoding** the response is `Json(post)`, which sets the content type.

### Dependencies

Go services usually hold their dependencies in a struct and hang handlers off
it as methods (`func (s *Server) getPost(...)`), with `main` building the
struct by hand or with wire/fx. In Autumn, the handler's parameter list is
that struct: each parameter is an extractor (`Db`, `PgPostRepository`, a
`#[service]` impl, `AppState`) that the framework builds per request from app
state. A `#[service]` declares its own fields with `fn deps(...)`, much as a
constructor would. See [Services and Dependency
Injection](#services-and-dependency-injection) above.

### Concurrency

There is no `go` keyword, but the model is close: handlers are async tasks on
a multi-threaded Tokio runtime, the way each Go request gets a goroutine. Two
habits change:

- **Fire-and-forget work** (`go sendEmail(...)`) becomes a `#[job]` when it
  must survive a restart or retry, and `tokio::spawn` when it need not.
- **Shared state** needs to be `Send + Sync`. Where Go would let a data race
  through to `go test -race`, Rust refuses to compile it.

---

## Cross-Framework Feature Map

This table maps the idiom you'd search for in each framework to the Autumn API
that covers it.

| Area        | Autumn                                                                              | Rails                                | Django                               | Laravel                              | Phoenix                              |
|-------------|-------------------------------------------------------------------------------------|--------------------------------------|--------------------------------------|--------------------------------------|--------------------------------------|
| Data        | `find_each`, `find_in_batches` (repo methods, keyset)                               | `find_each`, `find_in_batches`       | `.iterator()`                        | `chunk()`, `cursor()`                | `Repo.stream`                        |
| Data        | `find_or_create_by_<field>` → `(Model, bool)`                                        | `find_or_create_by`                  | `get_or_create()`                    | `firstOrCreate()`                    | `Repo` upsert (`on_conflict`)        |
| Data        | grouped aggregates: `count_grouped_by_x`, `sum_y_grouped_by_x`                       | `group(:x).count` / `.sum`           | `.values(...).annotate(Count/Sum)`   | `groupBy()->selectRaw`               | `Repo.aggregate` / `group_by`        |
| Data        | `#[state_machine(transitions(...))]` (on a `#[model]` String field)                  | AASM / Statesman gems                | `django-fsm`                         | `spatie/laravel-model-states`        | `Machinery`                          |
| Data        | audit actor attribution (`VersionEntry.actor`, `Model::history(...)`)                | paper_trail (`whodunnit`)            | django-simple-history                | `owen-it/laravel-auditing`           | `ex_audit`                           |
| Data        | migrations from model changes: `autumn schema diff --write-migration`               | —                                    | `makemigrations`                     | —                                    | —                                    |
| Data        | partial update: `Patch<T>` (absent, `null`, value) + `#[patch_input]`               | `params.permit` + `key?`             | DRF `partial=True`                   | `sometimes` rule (`Sometimes<T>` in Laravel for Rust) | `Ecto.Changeset.cast`                |
| Web         | JSON CRUD from `#[repository(Post, api = "/api/posts")]`                             | `resources :posts`                   | DRF `ModelViewSet`                   | `Route::apiResource`                 | `resources "/posts"`                 |
| Web         | `form_for(&changeset, action, method)`                                               | `form_for`, `form_with`              | `ModelForm`                          | `Form::model()` (LaravelCollective)  | `<.form for={@form}>`                |
| Web         | `Download` + HTTP Range/206 (`Download::from_bytes(...).into_response_ranged(&headers).await`)            | `send_file`, `send_data`             | `FileResponse` (Range)               | `response()->download()`             | `send_download`                      |
| Web         | `cache_for(Duration)` → `CacheControl` (defaults `private`)                          | `expires_in`, `fresh_when`           | `cache_control` decorator            | `Cache-Control` header               | `Plug.Conn` cache headers            |
| Web         | `Feed::atom(...)`, `Feed::rss(...)` (impl `IntoResponse`)                            | `atom_feed` builder                  | `django.contrib.syndication`         | `spatie/laravel-feed`                | —                                    |
| Web         | Server-Timing header (`[observability] server_timing = true`)                        | rack-mini-profiler (manual)          | manual                               | manual                               | manual                               |
| Realtime    | resumable SSE via Last-Event-ID (`sse::stream_resumable(...)`, `LastEventId`)        | `ActionController::Live`             | channels SSE                         | Broadcasting / SSE                   | Phoenix Channels / LiveView          |
| Mail        | suppression list (`SuppressionStore`, `MailBuilder::ignore_suppression()`)           | provider-side                        | `django-post-office`                 | provider-side                        | Swoosh / Bamboo                      |
| Mail        | CSS inlining at send (`MailBuilder::inline_css(true)`)                               | premailer-rails                      | Roadie                               | premailer                            | premailer                            |
| Concurrency | distributed advisory `Lock` (`Lock::new(...).try_lock()` / `.lock()`)               | `with_advisory_lock` gem             | `select_for_update` / advisory       | `Cache::lock()`                      | `:global` / Postgrex advisory        |
| Config      | `.env` auto-load in dev/test (+ `.env.example`)                                      | `dotenv-rails`                       | `django-environ`                     | built-in `.env` (phpdotenv)          | `Dotenvy`                            |
| Security    | `#[throttle(limit = 5, per = "1m", key = "ip")]`                                     | rack-attack, `rate_limit`            | `django-ratelimit`, DRF throttling   | `throttle:60,1` middleware           | `PlugAttack` / Hammer                |
| Security    | `autumn generate auth User` (+ `[auth.password]` policy, `[auth.remember]` remember-me) | `rails generate authentication`, Devise | `django.contrib.auth`, allauth     | Breeze / Fortify                     | `mix phx.gen.auth`                   |
| UI          | htmx `toast()` / `toast_region()` + `infinite_feed()` / `feed_page()` widgets        | Turbo Streams + flash                | messages framework                   | Livewire / Blade                     | LiveView streams (`phx-update`)      |
| UI          | `sparkline()`, `bar_chart()`, `line_chart()` (server-rendered SVG)                   | Chartkick                            | django-chartjs                       | Laravel Charts                       | Contex                               |
| Testing     | `TestClient::acting_as(user_id)` (+ `login_as`, `log_out`), cookie-jar client        | `sign_in` (Devise)                   | `force_login()`                      | `actingAs()` (exact namesake)        | `log_in_user` conn helper            |
| Testing     | job recorder asserts (`assert_job_enqueued`, `assert_job_enqueued_with`)             | `assert_enqueued_with` (ActiveJob)   | —                                    | `Queue::fake()`, `Bus::fake()`       | `Oban.Testing` `assert_enqueued`     |
| Testing     | query-count assert on a response (`assert_max_queries(n)`)                           | `assert_queries_count`               | `assertNumQueries`                   | `DB::getQueryLog()` (manual)         | —                                    |
| CLI         | `autumn test [--reset]` (isolated test DB + run suite)                               | `rails test`, `rails db:test:prepare`| `manage.py test`                     | `php artisan test`                   | `mix test`                           |
| CLI         | `autumn destroy <generator>` (revert a generator)                                   | `rails destroy` (exact namesake)     | —                                    | —                                    | —                                    |
| CLI         | `autumn i18n check [--strict]` (missing/unused keys)                                 | `i18n-tasks health`                  | `makemessages` / lint                | lang linters                         | `gettext.extract --check-up-to-date` |
| Ops         | actuator live logger reload + `/info` provenance (`LogLevels::set_logger_level`, `BuildProvenance`) | —                     | —                                    | Telescope / Horizon                  | —                                    |

## Concept Translation Cheat Sheet

| Concept                | Spring Boot            | Django                | Rails                  | Go                          | Autumn                          |
|------------------------|------------------------|-----------------------|------------------------|-----------------------------|---------------------------------|
| Entry point            | `@SpringBootApplication` | `manage.py`         | `config/application.rb` | `func main()`              | `#[autumn_web::main]`          |
| Route definition       | `@GetMapping`          | `urlpatterns`         | `routes.rb`            | `mux.HandleFunc` / chi      | `#[get("/path")]`              |
| Request handler        | Controller method      | View function         | Controller action      | `http.HandlerFunc`          | `async fn` with extractors      |
| DI container           | Spring IoC             | N/A (manual)          | N/A (manual)           | manual / wire / fx          | Axum extractors                 |
| ORM                    | JPA/Hibernate          | Django ORM            | Active Record          | GORM / sqlc / sqlx          | Diesel                          |
| Data model             | `@Entity`              | `models.Model`        | `ActiveRecord::Base`   | struct + tags               | `#[model]`                      |
| Repository             | `JpaRepository`        | Manager               | Active Record          | hand-written store          | `#[repository(Model)]`          |
| Service layer          | `@Service`             | Service class         | Service object         | struct with deps            | `#[service]`                    |
| Validation             | `@Valid`               | `Form.is_valid()`     | `validates`            | `go-playground/validator`   | `Valid<T>` + `validator`        |
| Error handling         | `@ExceptionHandler`    | Middleware             | `rescue_from`          | `if err != nil`             | `AutumnResult` + `?`            |
| Auth annotation        | `@PreAuthorize`        | `@login_required`     | `before_action`        | auth middleware             | `#[secured("role")]`            |
| Config file            | `application.yml`      | `settings.py`         | `config/*.yml`         | viper / envconfig           | `autumn.toml`                   |
| Profiles               | `spring.profiles`      | `DJANGO_SETTINGS_MODULE` | `RAILS_ENV`         | `APP_ENV` (by convention)   | `AUTUMN_ENV`                    |
| Background tasks       | `@Scheduled`           | Celery beat           | sidekiq-cron           | robfig/cron                 | `#[scheduled(every = "5m")]`    |
| Background jobs        | `@Async` / JMS         | Celery                | ActiveJob / Sidekiq    | asynq / River               | `#[job]`                        |
| Durable workflows      | Spring Batch / Camunda | Celery canvas         | Sidekiq batches        | Temporal                    | Autumn Harvest (`autumn-harvest`) |
| Template engine        | Thymeleaf              | Django templates      | ERB                    | `html/template` / templ     | Maud (compile-time HTML)        |
| Middleware             | Servlet Filter         | Middleware             | Rack middleware         | `func(http.Handler) http.Handler` | Tower layers              |
| Health check           | Actuator               | Custom                | `/up`                  | hand-written `/healthz`     | Built-in `/health`              |
| Migrations             | Flyway/Liquibase       | `manage.py migrate`   | `rails db:migrate`     | golang-migrate / goose      | `autumn migrate`                |
| Scaffolding            | Spring Initializr      | `startapp`            | `rails generate scaffold` | —                        | `autumn generate scaffold`      |
| CLI                    | Spring CLI             | `manage.py`           | `rails`                | `go` + Makefile             | `autumn`                        |
| Hot reload             | Spring DevTools        | Auto-reload           | `rails s`              | air                         | `autumn dev`                    |
| Request inspector / N+1 detection | Hibernate statistics | Django Debug Toolbar | `rack-mini-profiler` + `bullet` | pprof (manual) | `/_autumn/inspect` (dev only) |
| Batched iteration      | N/A (JPA scroll)       | `.iterator()`         | `find_each` / `find_in_batches` | `rows.Next()` loop | `repo.find_each(500)` / `repo.find_in_batches(1000)` |
| Find-or-create         | `getOrSave`            | `get_or_create()`     | `find_or_create_by`    | `INSERT ... ON CONFLICT`    | `repo.find_or_create_by_slug(slug, &new_post)` |
| Env file loading       | `.env` (spring-dotenv) | `django-environ`      | `dotenv-rails`         | godotenv                    | `.env` auto-load (dev/test)     |
| Response cache headers | `@Cacheable` / `Cache-Control` | `cache_control` decorator | `expires_in` / `fresh_when` | `w.Header().Set(...)` | `cache_for(Duration)` → `CacheControl` |
| Model-bound form       | Thymeleaf `th:object`  | `ModelForm`           | `form_for` / `form_with` | —                         | `form_for(&changeset, action, method)` |
| Request deadline       | `@Transactional(timeout)` / WebClient timeout | — | `Rack::Timeout`        | `context.WithTimeout`       | `[server.timeouts]` + `Deadline` |

---

## The Mindset Shift

### No runtime reflection

Spring, Django, and Rails all use runtime introspection to discover
controllers, models, and services. Autumn resolves everything at compile time.
If it compiles, the wiring is correct. Go developers already work without
reflection-driven wiring; the difference here is that macros write the
registration and query code that you would otherwise write by hand or produce
with `go generate`.

### Errors are values, not exceptions

There is no `try/catch`. Errors flow through `Result<T, E>` and the `?`
operator. This means every error path is visible in the type signature. If
you come from Go, this is familiar: `?` is `if err != nil { return err }`, and
the compiler will not let you ignore the error.

### No global state

Spring has an application context. Django has `settings`. Rails has
`Rails.application`. Go code often reaches for package-level variables.
Autumn passes state explicitly through extractors. If a handler needs the
database, it declares `db: Db` in its parameters.

### Compile-time guarantees

- Type-safe SQL queries (Diesel catches column mismatches at compile time)
- Type-safe HTML templates (Maud is Rust code, not string interpolation)
- Type-safe route parameters (a `Path<i64>` that receives "abc" fails at
  the extractor, not in your handler)

The compiler catches more, so the runtime surprises you less.
