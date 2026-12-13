//! The preview binary. `autumn dev --ui`, run in `examples/todo-app`, builds
//! and runs it.

fn main() -> std::io::Result<()> {
    autumn_ui::preview::run(todo_app_ui::catalogue())
}
