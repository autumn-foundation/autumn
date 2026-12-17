//! `#[repository(api, policy = …)]` routes list the policy level for the
//! generated `NewX` and `UpdateX`. A hand route that takes `NewX` picks its
//! own level.

use autumn_web::authorization::Policy;
use autumn_web::input::{SubmitAuthority, SubmitLevel};
use autumn_web::prelude::*;

mod schema {
    autumn_web::reexports::diesel::table! {
        widgets (id) {
            id -> Int8,
            name -> Text,
        }
    }
}

use schema::widgets;

#[autumn_web::model]
pub struct Widget {
    #[id]
    pub id: i64,
    #[validate(length(min = 1))]
    pub name: String,
}

#[derive(Default, Clone)]
pub struct WidgetPolicy;

impl Policy<Widget> for WidgetPolicy {}

#[autumn_web::repository(Widget, api = "/api/widgets", policy = WidgetPolicy)]
pub trait WidgetRepository {}

// The repository gives `NewWidget` no impl, so the app can declare one.
impl SubmitAuthority for NewWidget {
    const SUBMIT: SubmitLevel = SubmitLevel::Secured { roles: &[] };
}

#[post("/widgets/import")]
#[secured]
async fn import(Valid(Json(_widget)): Valid<Json<NewWidget>>) -> &'static str {
    "ok"
}

fn main() {
    let create = __autumn_route_info_widget_api_create();
    assert_eq!(create.api_doc.inputs.len(), 1);
    assert_eq!(create.api_doc.inputs[0].type_name, "NewWidget");
    assert_eq!(
        create.api_doc.inputs[0].submit,
        SubmitLevel::Authorize {
            action: "create",
            resource: "Widget"
        }
    );
    let update = __autumn_route_info_widget_api_update();
    assert_eq!(update.api_doc.inputs[0].type_name, "UpdateWidget");
    assert_eq!(
        update.api_doc.inputs[0].submit,
        SubmitLevel::Authorize {
            action: "update",
            resource: "Widget"
        }
    );
    assert!(__autumn_route_info_widget_api_list().api_doc.inputs.is_empty());
    let _ = routes![import];
}
