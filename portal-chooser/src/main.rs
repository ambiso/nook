use std::{cell::Cell, env, rc::Rc};

use gtk4::{Button, EventControllerKey, Label, Orientation, Window, gdk, glib, pango, prelude::*};

fn main() -> Result<(), String> {
    let args: Vec<_> = env::args().skip(1).collect();
    // Only the "link" operation has a link, and a guest application unless
    // the guest has none that can open it.
    let (sandbox, operation, initial, link) = match args.as_slice() {
        [sandbox, operation, initial] => (sandbox, operation, initial, None),
        [sandbox, operation, initial, link, application] => {
            (sandbox, operation, initial, Some((link, application)))
        }
        _ => return Err("expected sandbox, operation and initial choice".into()),
    };
    let action = match operation.as_str() {
        "open" => "open a file",
        "directory" => "choose a folder",
        "directories" => "choose folders",
        "save" => "save a file",
        "files" => "open files",
        "save-files" => "save files",
        "link" if link.is_some() => "open this link",
        _ => return Err(format!("unknown operation {operation}")),
    };
    if !matches!(initial.as_str(), "guest" | "host") {
        return Err(format!("unknown initial choice {initial}"));
    }

    gtk4::init().map_err(|error| error.to_string())?;
    let content = gtk4::Box::new(Orientation::Vertical, 18);
    content.set_margin_top(24);
    content.set_margin_bottom(24);
    content.set_margin_start(24);
    content.set_margin_end(24);
    content.append(&Label::new(Some(&format!(
        "Where do you want to {action}?"
    ))));
    if let Some((link, _)) = link {
        let label = Label::new(Some(link));
        label.set_wrap(true);
        label.set_wrap_mode(pango::WrapMode::Char);
        label.set_max_width_chars(60);
        // A hyphen at a line break would look like part of the link.
        let attributes = pango::AttrList::new();
        attributes.insert(pango::AttrInt::new_insert_hyphens(false));
        label.set_attributes(Some(&attributes));
        content.append(&label);
    }
    let guest = match link {
        Some((_, application)) if !application.is_empty() => {
            format!("Guest ({sandbox}, {application})")
        }
        _ => format!("Guest ({sandbox})"),
    };
    let buttons = gtk4::Box::new(Orientation::Horizontal, 8);
    buttons.set_homogeneous(true);
    content.append(&buttons);
    let window = Window::builder()
        .title("Nook")
        .resizable(false)
        .child(&content)
        .build();

    let main_loop = glib::MainLoop::new(None, false);
    let choice = Rc::new(Cell::new("cancel"));
    for (value, label) in [
        ("guest", guest),
        ("host", "Host".into()),
        ("cancel", "Cancel".into()),
    ] {
        let button = Button::with_label(&label);
        if value == "guest" && matches!(link, Some((_, application)) if application.is_empty()) {
            button.set_sensitive(false);
        }
        buttons.append(&button);
        if value == initial {
            button.grab_focus();
        }
        let choice = choice.clone();
        let main_loop = main_loop.clone();
        button.connect_clicked(move |_| {
            choice.set(value);
            main_loop.quit();
        });
    }

    let keys = EventControllerKey::new();
    let on_key = main_loop.clone();
    keys.connect_key_pressed(move |_, key, _, _| {
        if key == gdk::Key::Escape {
            on_key.quit();
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    window.add_controller(keys);
    let on_close = main_loop.clone();
    window.connect_close_request(move |_| {
        on_close.quit();
        glib::Propagation::Proceed
    });
    // GTK hides the focus ring when the window opens and again after three
    // seconds. Keep it, so it is always clear which button Enter activates.
    window.connect_focus_visible_notify(|window| window.set_focus_visible(true));
    window.present();
    main_loop.run();
    println!("{}", choice.get());
    Ok(())
}
