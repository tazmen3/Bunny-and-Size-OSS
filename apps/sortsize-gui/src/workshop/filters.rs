use super::*;
use sortsize_core::view_filter::Syntax;

#[derive(Clone)]
pub(super) struct Request {
    pub source: u64,
    pub inventory: InventoryId,
    pub generation: GenerationId,
    pub patterns: [String; 4],
    pub syntax: Syntax,
    pub hide_empty: bool,
}

pub(super) struct Feedback {
    pub state: i32,
    pub error: String,
}

fn available(host: &Host, lane: &service::Lane) -> bool {
    // The worker can report a rejected expression before the refreshed page arrives.
    // Another filter may supersede that refresh while the same inventory is visible.
    let filter_refresh =
        host.filter_source == lane.source_epoch && host.filter_epoch == Some(lane.view_epoch);
    (lane.direct_view == Some(lane.source_epoch) || lane.reader_active)
        && host.current.as_ref().is_some_and(|page| {
            (page.epoch == lane.view_epoch || filter_refresh) && !page.busy && page.measure_ready
        })
}

pub(super) fn scope(mut scope: String, request: Option<&Request>) -> String {
    let Some(request) = request else { return scope };
    if !scope.is_empty() {
        scope.push_str(" · ");
    }
    scope.push_str(tr!("Filtered inventory totals"));
    scope.push_str(if request.syntax == Syntax::Regex {
        " (regex)"
    } else {
        " (glob)"
    });
    for (pattern, label) in request.patterns.iter().zip([
        tr_in!("ui", "Include name"),
        tr_in!("ui", "Include path"),
        tr_in!("ui", "Exclude name"),
        tr_in!("ui", "Exclude path"),
    ]) {
        if !pattern.is_empty() {
            scope.push_str(" · ");
            scope.push_str(label);
            scope.push_str(" = ");
            scope.extend(pattern.chars().take(128));
            if pattern.chars().nth(128).is_some() {
                scope.push('…');
            }
        }
    }
    if request.hide_empty {
        scope.push_str(" · ");
        scope.push_str(tr_in!("ui", "Hide empty folders"));
    }
    scope
}

pub(super) fn connect(window: &SortSizeWindow, host: &Rc<RefCell<Host>>) {
    let weak = window.as_weak();
    let host = host.clone();
    window.on_apply_tree_filters(move || {
        let Some(window) = weak.upgrade() else { return };
        let mut host = host.borrow_mut();
        let Some(page) = host.current.as_ref() else {
            return;
        };
        let fields = [
            window.get_filter_include_name(),
            window.get_filter_include_path(),
            window.get_filter_exclude_name(),
            window.get_filter_exclude_path(),
        ];
        if fields.iter().any(|field| field.len() > 1024) {
            window.set_filter_state(4);
            return;
        }
        {
            let mut lane = host.service.lane.lock().unwrap();
            if !available(&host, &lane) {
                return;
            }
            lane.filter_request = Some(Request {
                source: lane.source_epoch,
                inventory: page.frame.stamp.context.inventory,
                generation: page.frame.stamp.context.generation,
                patterns: fields.map(|field| field.to_string()),
                syntax: if window.get_filter_syntax() == 1 {
                    Syntax::Regex
                } else {
                    Syntax::Glob
                },
                hide_empty: window.get_filter_hide_empty(),
            });
            lane.filter_feedback = None;
        }
        host.navigate(Navigate::Refresh);
        host.filter_epoch = Some(host.epoch);
        window.set_filter_state(1);
        window.set_filter_error("".into());
    });
}

pub(super) fn poll(window: &SortSizeWindow, host: &mut Host) {
    let mut lane = host.service.lane.lock().unwrap();
    if lane.source_epoch != host.filter_source {
        host.filter_source = lane.source_epoch;
        host.filter_epoch = None;
        window.set_filter_state(0);
        window.set_filter_error("".into());
    }
    let available = available(host, &lane);
    if window.get_filter_available() != available {
        window.set_filter_available(available);
    }
    if let Some((source, feedback)) = lane.filter_feedback.take()
        && source == lane.source_epoch
    {
        window.set_filter_state(feedback.state);
        window.set_filter_error(feedback.error.into());
    } else if lane.direct_view.is_none() && !lane.reader_active && window.get_filter_state() != 0 {
        window.set_filter_state(0);
    }
}
