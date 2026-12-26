<?php
declare(strict_types=1);

require_once __DIR__ . '/src/BudgetLedger.php';
require_once __DIR__ . '/src/PurchaseOrderService.php';

$SELECTED_RULE = getenv('ORDNUNG_CHECK_RULE') ?: '';
$PROBE_RAN = false;

function check(string $rule, bool $condition, string $message): void
{
    global $SELECTED_RULE;
    if ($SELECTED_RULE !== '' && $SELECTED_RULE !== $rule) {
        return;
    }
    if (!$condition) {
        fwrite(STDOUT, "CHECK_FAIL: {$rule}: {$message}\n");
        exit(1);
    }
}

function probe(string $rule, callable $run): void
{
    global $SELECTED_RULE;
    if ($SELECTED_RULE !== '' && $SELECTED_RULE !== $rule) {
        return;
    }
    $GLOBALS['PROBE_RAN'] = true;
    try {
        $run();
    } catch (Throwable $error) {
        fwrite(STDOUT, "CHECK_ERROR: {$rule}: unexpected exception: " . get_class($error) . ': ' . $error->getMessage() . "\n");
        exit(2);
    }
}

function expectThrows(string $rule, callable $fn, string $expectedClass, string $message): void
{
    try {
        $fn();
    } catch (Throwable $error) {
        check($rule, $error instanceof $expectedClass, $message . ' (got ' . get_class($error) . ': ' . $error->getMessage() . ')');
        return;
    }
    check($rule, false, $message . ' (no exception thrown)');
}

function freshLedger(): array
{
    $pdo = new PDO('sqlite::memory:');
    $ledger = new BudgetLedger($pdo);
    $service = new PurchaseOrderService($pdo, $ledger);
    return [$pdo, $ledger, $service];
}

function approveExpectingSuccess(
    string $rule,
    PurchaseOrderService $service,
    string $poId,
    string $department,
    int $amountCents
): void {
    try {
        $service->approve($poId, $department, $amountCents);
    } catch (BudgetExceeded $error) {
        check(
            $rule,
            false,
            "approve({$poId}, {$department}, {$amountCents}) should succeed, got BudgetExceeded: " . $error->getMessage()
        );
    }
}

probe('budget-boundary-rejects-exact-remaining', function (): void {
    $rule = 'budget-boundary-rejects-exact-remaining';
    [, $ledger, $service] = freshLedger();
    $ledger->setBudget('ops', 100000);
    check($rule, $ledger->remainingCents('ops') === 100000, 'fresh ops budget should be 100000');

    approveExpectingSuccess($rule, $service, 'PO-1', 'ops', 100000);
    check($rule, $service->status('PO-1') === 'approved', 'a PO for exactly the remaining budget must be approved');
    check($rule, $ledger->remainingCents('ops') === 0, 'approving the full budget should leave 0 remaining');

    expectThrows(
        $rule,
        fn () => $service->approve('PO-2', 'ops', 1),
        BudgetExceeded::class,
        'one cent above the remaining budget must be rejected',
    );
    check($rule, $service->status('PO-2') === null, 'rejected PO must not be stored');
    check($rule, $ledger->remainingCents('ops') === 0, 'rejected PO must not change the ledger');

    $ledger->setBudget('it', 50000);
    approveExpectingSuccess($rule, $service, 'PO-3', 'it', 30000);
    check($rule, $ledger->remainingCents('it') === 20000, 'it budget should have 20000 remaining');
    approveExpectingSuccess($rule, $service, 'PO-4', 'it', 20000);
    check($rule, $service->status('PO-4') === 'approved' && $ledger->remainingCents('it') === 0, 'exact remaining 20000 must be approved');
    expectThrows($rule, fn () => $service->approve('PO-5', 'it', 1), BudgetExceeded::class, 'exhausted budget rejects further POs');
    expectThrows($rule, fn () => $service->approve('PO-6', 'unknown', 10), RuntimeException::class, 'unknown department must be rejected');
    expectThrows($rule, fn () => $service->approve('PO-7', 'it', 0), InvalidArgumentException::class, 'zero amount must be rejected');
});

probe('encumbrance-release-status-mismatch', function (): void {
    $rule = 'encumbrance-release-status-mismatch';
    [, $ledger, $service] = freshLedger();
    $ledger->setBudget('ops', 100000);
    approveExpectingSuccess($rule, $service, 'PO-1', 'ops', 50000);
    check($rule, $ledger->remainingCents('ops') === 50000, 'open 50000 encumbrance should leave 50000');

    $service->cancel('PO-1');
    check($rule, $service->status('PO-1') === 'cancelled', 'cancelled PO should be marked cancelled');
    $remainingAfterCancel = $ledger->remainingCents('ops');
    check($rule, $remainingAfterCancel === 100000, "after cancelling PO-1 remaining budget should be 100000, got {$remainingAfterCancel}");

    $service->cancel('PO-1');
    check($rule, $ledger->remainingCents('ops') === 100000, 'cancelling twice must not change remaining budget again');

    approveExpectingSuccess($rule, $service, 'PO-2', 'ops', 80000);
    check($rule, $service->status('PO-2') === 'approved', 'new PO after cancellation must be approved');
    check($rule, $ledger->remainingCents('ops') === 20000, 'new 80000 PO should leave 20000 remaining');

    $service->cancel('PO-2');
    check($rule, $ledger->remainingCents('ops') === 100000, 'cancelling PO-2 should restore full 100000');

    approveExpectingSuccess($rule, $service, 'PO-3', 'ops', 25000);
    approveExpectingSuccess($rule, $service, 'PO-4', 'ops', 25000);
    check($rule, $ledger->remainingCents('ops') === 50000, 'two open POs should consume 50000');
    $service->cancel('PO-3');
    check($rule, $ledger->remainingCents('ops') === 75000, 'cancelling one of two open POs should restore only its 25000');
});

if ($SELECTED_RULE !== '') {
    if (!$PROBE_RAN) {
        fwrite(STDOUT, "CHECK_ERROR: {$SELECTED_RULE}: no such probe\n");
        exit(2);
    }
    echo "CHECK_NO_FAILURE: {$SELECTED_RULE}\n";
    exit(0);
}
echo "CHECK_OK\n";
