<?php
declare(strict_types=1);

require_once __DIR__ . '/src/OrderRepository.php';
require_once __DIR__ . '/src/RevenueReport.php';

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

probe('split-payments-duplicate-revenue', function (): void {
    $rule = 'split-payments-duplicate-revenue';
    $pdo = new PDO('sqlite::memory:');
    $repository = new OrderRepository($pdo);
    $report = new RevenueReport($pdo);

    // April: split-paid order inside the month.
    $repository->addOrder('ord-split', 'paid', '2026-04-30T23:59:59Z');
    $repository->addLine('ord-split', 10000);
    $repository->addLine('ord-split', 2500);
    $repository->addPayment('pay-split-1', 'ord-split', 'settled', 5000);
    $repository->addPayment('pay-split-2', 'ord-split', 'settled', 7500);

    // April: single paid order with one settled and one failed attempt.
    $repository->addOrder('ord-single', 'paid', '2026-04-15T10:00:00Z');
    $repository->addLine('ord-single', 8000);
    $repository->addPayment('pay-single-1', 'ord-single', 'settled', 8000);
    $repository->addPayment('pay-single-2', 'ord-single', 'failed', 8000);

    // April: first instant of the month, split across two settled payments.
    $repository->addOrder('ord-first', 'paid', '2026-04-01T00:00:00Z');
    $repository->addLine('ord-first', 3000);
    $repository->addLine('ord-first', 1000);
    $repository->addPayment('pay-first-1', 'ord-first', 'settled', 2000);
    $repository->addPayment('pay-first-2', 'ord-first', 'settled', 2000);

    // Outside the month boundaries.
    $repository->addOrder('ord-march', 'paid', '2026-03-31T23:59:59Z');
    $repository->addLine('ord-march', 7000);
    $repository->addPayment('pay-march-1', 'ord-march', 'settled', 7000);

    $repository->addOrder('ord-may', 'paid', '2026-05-01T00:00:00Z');
    $repository->addLine('ord-may', 9000);
    $repository->addPayment('pay-may-1', 'ord-may', 'settled', 4000);
    $repository->addPayment('pay-may-2', 'ord-may', 'settled', 5000);

    // Non-revenue statuses inside the month.
    $repository->addOrder('ord-pending', 'pending', null);
    $repository->addLine('ord-pending', 4500);
    $repository->addPayment('pay-pending-1', 'ord-pending', 'settled', 4500);

    $repository->addOrder('ord-cancelled', 'cancelled', '2026-04-10T09:00:00Z');
    $repository->addLine('ord-cancelled', 6000);
    $repository->addPayment('pay-cancelled-1', 'ord-cancelled', 'settled', 6000);

    $april = $report->netRevenueCents('2026-04');
    check($rule, $april === 24500, "April net revenue should be 24500 cents, got {$april}");
    $may = $report->netRevenueCents('2026-05');
    check($rule, $may === 9000, "May net revenue should be 9000 cents, got {$may}");
    $march = $report->netRevenueCents('2026-03');
    check($rule, $march === 7000, "March net revenue should be 7000 cents, got {$march}");
    $june = $report->netRevenueCents('2026-06');
    check($rule, $june === 0, "June net revenue should be 0 cents, got {$june}");

    expectThrows($rule, fn () => $report->netRevenueCents('2026-4'), InvalidArgumentException::class, 'single-digit month must be rejected');
    expectThrows($rule, fn () => $report->netRevenueCents('2026-13'), InvalidArgumentException::class, 'month 13 must be rejected');
    expectThrows($rule, fn () => $report->netRevenueCents('not-a-month'), InvalidArgumentException::class, 'garbage month must be rejected');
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
