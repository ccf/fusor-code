use fusor_protocol::task::TaskState;

/// The replayed move and the reminder after a truncated replay share a row.
pub(crate) fn restart(to: TaskState) -> &'static str {
    match to {
        TaskState::MergeQueue => "Resumed, queued to merge",
        TaskState::LeadDecision => "Resumed, waiting for the lead",
        _ => "Task resumed",
    }
}

/// A decision or setback recorded by the task machine. A retry can exhaust
/// its allowance and go to the lead or stop instead. Read the destination
/// as well as the event, including when replaying an earlier session.
pub(super) fn describe(
    from: TaskState,
    to: TaskState,
    event: &str,
) -> Option<(char, &'static str)> {
    use TaskState::*;
    Some(match (event, from, to) {
        ("Accept", Review, MergeQueue) => ('✓', "Accepted by the lead"),
        ("Reject", Review, Running) => ('✗', "The lead rejected the result, retrying"),
        ("Reject", Review, Takeover) => ('✗', "The lead rejected the result and took over"),
        ("Reject", Review, Abandoned) => (
            '✗',
            "The lead rejected the result, stopped at the retry limit",
        ),
        ("GatesFailed", Gates, Running) => ('✗', "Checks failed, retrying"),
        ("GatesFailed", Gates, Takeover) => ('✗', "Checks failed, the lead took over"),
        ("GatesFailed", Gates, Abandoned) => ('✗', "Checks failed, stopped at the retry limit"),
        // A failed capture also takes this path, before any checks can run.
        ("GatesFlaky", Gates, Gates) => ('✗', "Could not verify the change, retrying"),
        ("GatesFlaky", Gates, LeadDecision) => {
            ('✗', "Could not verify the change, waiting for the lead")
        }
        ("DiffTooLarge", Review, LeadDecision) => ('✗', "The change is too large to review"),
        ("SetupFailed", Setup, LeadDecision) => ('✗', "Setup failed, waiting for the lead"),
        ("Crashed", Running, Running) => ('✗', "The sidekick failed, retrying"),
        ("Crashed", Running, LeadDecision) => ('✗', "The sidekick failed, waiting for the lead"),
        ("Malformed", Running, Running) => ('✗', "No valid report, retrying"),
        ("Malformed", Running, LeadDecision) => ('✗', "No valid report, waiting for the lead"),
        ("ForeignProcess", Running, LeadDecision) => {
            ('✗', "Could not confirm all processes had stopped")
        }
        // An interrupt can also end the sidekick's budgeted run.
        ("BudgetEnded", Running, LeadDecision) => ('✗', "Out of time or budget, or interrupted"),
        ("ReportBlocked { window: true }", Running, LeadDecision) => {
            ('→', "The sidekick is running out of context")
        }
        ("ReportBlocked { window: false }", Running, LeadDecision) => {
            ('→', "The sidekick is blocked, waiting for the lead")
        }
        // Private queries move before the result reaches the lead.
        ("CitationsChecked", CitationCheck, Delivered) => ('✓', "Query checks complete"),
        ("Reconcile(interrupted_scout)", _, Cancelled) => ('✗', "Scout interrupted and cancelled"),

        ("Answer", LeadDecision, Queued) => ('→', "The lead answered, retrying setup"),
        ("Answer", LeadDecision, Running) => ('→', "The lead answered, resuming work"),
        ("RaiseBudget", LeadDecision, Queued) => {
            ('→', "The lead raised the budget, retrying setup")
        }
        ("RaiseBudget", LeadDecision, Running) => {
            ('→', "The lead raised the budget, resuming work")
        }
        ("Split", LeadDecision, Cancelled) => ('→', "The lead split the task"),
        ("Rebrief", _, Cancelled) => ('→', "The lead replaced the task with a new brief"),
        ("Superseded", _, Cancelled) => ('✗', "Cancelled after the plan changed"),
        ("Superseded", _, LeadDecision) => ('→', "The plan changed, waiting for the lead"),
        ("KeepSuperseded", LeadDecision, MergeQueue) => {
            ('→', "The lead kept the result, queued to merge")
        }
        ("GiveUp", LeadDecision, Abandoned) => ('✗', "The lead gave up the task"),
        ("TakeOver", _, Takeover) => ('→', "The lead took over"),
        ("TakeOver", _, Abandoned) => ('✗', "Stopped at the takeover limit"),
        ("TakeoverDone", Takeover, TakeoverGates) => ('→', "Checking the lead's work"),
        ("TakeoverGatesPass", TakeoverGates, MergeQueue) => {
            ('✓', "The lead's work passed checks, queued to merge")
        }
        ("NoGate", TakeoverGates, MergeQueue) => ('→', "No checks available, queued to merge"),
        ("TakeoverGatesFail", TakeoverGates, Takeover) => {
            ('✗', "Could not verify the lead's work, back to the lead")
        }
        ("TakeoverGatesFail", TakeoverGates, Abandoned) => (
            '✗',
            "Could not verify the lead's work, stopped at the takeover limit",
        ),
        ("TakeoverGatesInfra", TakeoverGates, Takeover) => {
            ('✗', "Checks could not finish, back to the lead")
        }
        ("TakeoverCannot", TakeoverGates, Abandoned) => {
            ('✗', "The lead ran out of time or budget during checks")
        }
        ("TakeoverCannot", Takeover, Abandoned) => ('✗', "The lead could not finish the task"),

        ("MergeFlaky", MergeQueue, MergeQueue) => ('✗', "Merge failed, retrying"),
        ("MergeFlaky", MergeQueue, LeadDecision) => {
            ('✗', "Merge failed again, waiting for the lead")
        }
        ("MergeConflict", MergeQueue, LeadDecision) => {
            ('✗', "Merge conflict, waiting for the lead")
        }
        ("MergeGatesFailed", MergeQueue, LeadDecision) => {
            ('✗', "A check failed on the combined changes")
        }
        ("PatchChanged", MergeQueue, Review) => {
            ('→', "The change differs after rebase, back in review")
        }
        ("ExecutableConfigRefused", MergeQueue, LeadDecision) => {
            ('✗', "No approval to merge files that can run commands")
        }
        ("RunLimit", MergeQueue, MergeQueue) => ('→', "Run limit reached, still queued to merge"),

        ("ProviderLimit", _, Waiting) => ('→', "Waiting after a rate limit"),
        ("ProviderPause", _, _) if from == to => ('→', "Paused by the provider"),
        ("LimitLifted", Waiting, _) => ('→', "Retrying after the rate limit"),
        ("SidekickChanged", _, Running) => ('→', "Retrying with a different sidekick"),
        ("Restart", _, _) => ('→', restart(to)),
        ("UserAnswered", Parked, _) => ('→', "You answered"),
        ("UserCancelled", Parked, Cancelled) => ('✗', "You cancelled the task"),
        ("UserAbandoned", Parked, Abandoned) => ('✗', "You gave up the task"),
        // Routine moves need no announcement. Cancellations, parking,
        // overrides and merges have their own records with more detail.
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::describe;
    use fusor_protocol::task::TaskState::*;

    #[test]
    fn acceptance_is_a_decision_not_a_queue_position() {
        assert_eq!(
            describe(Review, MergeQueue, "Accept"),
            Some(('✓', "Accepted by the lead"))
        );
        for (from, event) in [
            (LeadDecision, "KeepSuperseded"),
            (TakeoverGates, "TakeoverGatesPass"),
            (TakeoverGates, "NoGate"),
            (Parked, "Restart"),
        ] {
            let (_, text) = describe(from, MergeQueue, event).unwrap();
            assert!(
                text.contains("queued") && !text.contains("accepted"),
                "{text}"
            );
        }
        assert_eq!(describe(Takeover, MergeQueue, "Accept"), None);
        assert_eq!(describe(Review, MergeQueue, "unknown"), None);
    }

    #[test]
    fn failed_attempts_say_where_the_work_went() {
        for (from, event, retry) in [
            (Running, "Crashed", Running),
            (Running, "Malformed", Running),
            (Gates, "GatesFlaky", Gates),
            (MergeQueue, "MergeFlaky", MergeQueue),
        ] {
            assert!(describe(from, retry, event).unwrap().1.contains("retrying"));
            let (mark, text) = describe(from, LeadDecision, event).unwrap();
            assert_eq!(mark, '✗');
            assert!(
                text.contains("lead") && !text.contains("retrying"),
                "{text}"
            );
        }
        for (from, event, cause) in [
            (Review, "Reject", "rejected"),
            (Gates, "GatesFailed", "failed"),
        ] {
            for (to, action) in [
                (Running, "retrying"),
                (Takeover, "took over"),
                (Abandoned, "stopped"),
            ] {
                let (mark, text) = describe(from, to, event).unwrap();
                assert_eq!(mark, '✗');
                assert!(text.contains(cause) && text.contains(action), "{text}");
            }
        }
    }

    #[test]
    fn checking_a_query_alone_does_not_prove_the_lead_received_it() {
        for (event, reason) in [
            ("ReportBlocked { window: true }", "context"),
            ("ReportBlocked { window: false }", "blocked"),
        ] {
            assert!(
                describe(Running, LeadDecision, event)
                    .unwrap()
                    .1
                    .contains(reason)
            );
        }
        assert_eq!(
            describe(CitationCheck, Delivered, "CitationsChecked"),
            Some(('✓', "Query checks complete"))
        );
        assert_eq!(
            describe(Delivered, Cancelled, "Reconcile(interrupted_scout)"),
            Some(('✗', "Scout interrupted and cancelled"))
        );
    }

    #[test]
    fn routine_moves_and_events_with_their_own_record_do_not_repeat() {
        for (from, to, event) in [
            (Queued, Running, "SlotFree"),
            (Running, Gates, "ReportDone"),
            (Gates, Review, "GatesPassed"),
            (MergeQueue, Merged, "MergedGatesPass"),
            (Running, Cancelled, "Cancel"),
            (LeadDecision, MergeQueue, "GatesOverridden"),
            (MergeQueue, Parked, "Reconcile(merge_conflict)"),
            (MergeQueue, Parked, "ExecutableConfigRefused"),
        ] {
            assert_eq!(describe(from, to, event), None, "{event}");
        }
    }
}
