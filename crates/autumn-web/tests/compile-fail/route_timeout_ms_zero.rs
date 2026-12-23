use autumn_web::get;

#[get("/report", timeout_ms = 0)]
async fn report() -> &'static str {
    "report"
}

fn main() {}
