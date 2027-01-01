//! Issue #1706: the accessible forms of the typed a11y primitives compile.
//!
//! Each primitive can only be constructed with an accessible name, and only a
//! labeled `TextField` can be rendered — these are exactly those forms.

use autumn_web::a11y::{
    Button, ButtonType, Checkbox, FileField, Img, Link, MenuItem, RadioGroup, RadioOption, Select,
    SelectOption, TextArea, TextField,
};
use autumn_web::html;
use maud::ToHtml;

fn main() {
    // Informative image: alt is a required positional argument.
    let _informative = Img::new("/logo.png", "Company logo")
        .class("logo")
        .width(120)
        .height(40)
        .to_html();

    // Decorative image: explicit empty alt, opt-in.
    let _decorative = Img::decorative("/divider.png").to_html();

    // Text button carries its own accessible name.
    let _save = Button::new("Save").submit().to_html();

    // Icon button routes the accessible name to aria-label.
    let icon = html! { span aria-hidden="true" { "x" } };
    let _close = Button::icon(icon, "Close").kind(ButtonType::Button).to_html();

    // A labeled text field is renderable; the label is associated with the input.
    let _email = TextField::new("email")
        .input_type("email")
        .required()
        .label("Email address")
        .to_html();

    // aria-label and aria-labelledby are equally valid labeling strategies.
    let _search = TextField::new("q").aria_label("Search").to_html();
    let _named = TextField::new("q").labelled_by("search-heading").to_html();

    // A labeled field carrying the scaffold wrapper/validation attributes still
    // renders — the presentational/constraint setters never lift the label
    // obligation, they only enrich a field that already has (or later gets) a
    // label.
    let _constrained = TextField::new("title")
        .class("autumn-field__input")
        .aria_invalid(false)
        .described_by("title-error")
        .required()
        .aria_required()
        .minlength(3)
        .maxlength(120)
        .label("Title")
        .to_html();
    let _ratio = TextField::new("ratio")
        .input_type("number")
        .min("0")
        .max("1")
        .step("any")
        .aria_label("Ratio")
        .to_html();

    // Link carries its visible text as the accessible name; href + text are both
    // required.
    let _about = Link::new("/about", "About us").class("nav").to_html();

    // A link opening in a new tab sets rel="noopener noreferrer".
    let _docs = Link::new("https://example.com", "Docs").new_tab().to_html();

    // Icon-only link routes the accessible name to aria-label.
    let glyph = html! { span aria-hidden="true" { "gh" } };
    let _github = Link::icon("https://example.com", glyph, "GitHub").to_html();

    // Menu item defaults to a button with role="menuitem".
    let _settings = MenuItem::new("Settings").to_html();

    // A menu item with an href renders as a link-style item.
    let _home = MenuItem::new("Home").href("/").to_html();

    // Icon-only menu item keeps its accessible name via aria-label.
    let cog = html! { span aria-hidden="true" { "*" } };
    let _icon_item = MenuItem::new("Settings").icon(cog).class("item").to_html();

    // A labeled text area is renderable; the value rides as text content.
    let _bio = TextArea::new("bio")
        .rows(6)
        .cols(40)
        .maxlength(500)
        .value("Hello")
        .label("Bio")
        .to_html();

    // A labeled select renders its typed options.
    let _role = Select::new("role")
        .option("", "— Select —")
        .options([
            SelectOption::new("admin", "Admin").selected(),
            SelectOption::new("user", "User"),
        ])
        .selected_value("user")
        .required()
        .aria_required()
        .label("Role")
        .to_html();

    // A labeled checkbox for a boolean field.
    let _terms = Checkbox::new("accept_terms")
        .value("true")
        .checked(true)
        .required()
        .label("I accept the terms")
        .to_html();

    // A labeled file field — no derived aria-label competes with the visible label.
    let _avatar = FileField::new("avatar")
        .accept("image/*")
        .multiple()
        .label("Avatar")
        .to_html();

    // A labeled radio group: every choice names itself, the group names itself,
    // and the group always carries at least one choice.
    let _speed = RadioGroup::new("speed", RadioOption::new("standard", "Standard"))
        .options([
            RadioOption::new("express", "Express"),
            RadioOption::new("overnight", "Overnight").disabled(),
        ])
        .checked_value("express")
        .required()
        .aria_required()
        .label("Shipping speed")
        .to_html();

    // aria-label names the group without a visible legend.
    let _billing = RadioGroup::new("billing", RadioOption::new("monthly", "Monthly"))
        .aria_label("Billing period")
        .to_html();

    // The hx-* escape hatch keeps the typed label obligation on the htmx path.
    let _live = TextField::new("username")
        .hx("post", "/validate/username")
        .hx("trigger", "blur")
        .label("Username")
        .to_html();
    let _live_area = TextArea::new("bio").hx("post", "/validate/bio").aria_label("Bio").to_html();
    let _live_select = Select::new("role")
        .option("user", "User")
        .hx("get", "/roles")
        .aria_label("Role")
        .to_html();
    let _live_check = Checkbox::new("subscribe").hx("post", "/toggle").aria_label("Subscribe").to_html();
    let _live_file = FileField::new("doc").hx("post", "/scan").labelled_by("doc-heading").to_html();
}
