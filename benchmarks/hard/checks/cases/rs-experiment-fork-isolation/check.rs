mod experimentBranch;

use experimentBranch::ExperimentBranch;

fn check(condition: bool, message: &str) {
    if !condition {
        println!("CHECK_FAIL: {}", message);
        std::process::exit(1);
    }
}

fn main() {
    let base = ExperimentBranch::new();
    base.assign(1, "control");
    base.assign(2, "control");

    let branch = base.fork();
    check(branch.variant_for(1).as_deref() == Some("control"), "fork did not copy existing assignments");

    branch.assign(2, "treatment");
    branch.assign(3, "treatment");
    check(
        base.variant_for(2).as_deref() == Some("control"),
        "branch write leaked into the original branch",
    );
    check(base.variant_for(3).is_none(), "new branch user leaked into the original branch");
    check(branch.variant_for(3).as_deref() == Some("treatment"), "fork lost its own new assignment");

    base.assign(4, "control");
    check(branch.variant_for(4).is_none(), "original write leaked into the fork");

    let snapshot = base.fork();
    branch.assign(5, "treatment-v2");
    check(snapshot.variant_for(5).is_none(), "later fork write leaked into the snapshot");
    check(
        snapshot.variant_for(2).as_deref() == Some("control"),
        "snapshot does not reflect the original state at fork time",
    );

    println!("CHECK_OK");
}
