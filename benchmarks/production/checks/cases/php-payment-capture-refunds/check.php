<?php
declare(strict_types=1);

require_once __DIR__ . '/src/PaymentLedger.php';
require_once __DIR__ . '/src/PaymentService.php';
require_once __DIR__ . '/src/RefundService.php';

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

probe('capture-idempotency-key-not-merchant-scoped', function (): void {
    $rule = 'capture-idempotency-key-not-merchant-scoped';
    $ledger = new PaymentLedger();
    $ledger->authorize('m-100', 'ch-a', 5000);
    $ledger->authorize('m-200', 'ch-b', 7000);
    $service = new PaymentService($ledger);

    $first = $service->capture('m-100', 'ch-a', 'cap-1', 1200);
    check($rule, $first['chargeId'] === 'ch-a' && $first['amountCents'] === 1200 && $first['capturedCents'] === 1200, 'first merchant capture should return ch-a result');
    check($rule, $ledger->get('ch-a')['capturedCents'] === 1200, 'ch-a should have 1200 captured');

    $second = $service->capture('m-200', 'ch-b', 'cap-1', 2500);
    check(
        $rule,
        $second['chargeId'] === 'ch-b' && $second['amountCents'] === 2500 && $second['capturedCents'] === 2500,
        'merchant m-200 using its own cap-1 key must capture ch-b, got ' . json_encode($second),
    );
    check($rule, $ledger->get('ch-b')['capturedCents'] === 2500, 'ch-b ledger entry should show 2500 captured');
    check($rule, $ledger->get('ch-a')['capturedCents'] === 1200, 'm-200 capture must not alter ch-a');

    $repeat = $service->capture('m-200', 'ch-b', 'cap-1', 2500);
    check($rule, $repeat === $second, 'repeating m-200 cap-1 must return the stored result');
    check($rule, $ledger->get('ch-b')['capturedCents'] === 2500, 'repeating m-200 cap-1 must not capture again');
    $repeatA = $service->capture('m-100', 'ch-a', 'cap-1', 1200);
    check($rule, $repeatA === $first, 'repeating m-100 cap-1 must return the stored result');
    check($rule, $ledger->get('ch-a')['capturedCents'] === 1200, 'repeating m-100 cap-1 must not capture again');

    $rest = $service->capture('m-200', 'ch-b', 'cap-2', 4500);
    check($rule, $rest['capturedCents'] === 7000, 'second capture on ch-b should bring captured total to 7000');
    expectThrows($rule, fn () => $service->capture('m-200', 'ch-b', 'cap-3', 1), RuntimeException::class, 'capture above authorization must fail');
    expectThrows($rule, fn () => $service->capture('m-100', 'ch-b', 'cap-4', 100), RuntimeException::class, 'merchant cannot capture another merchant charge');
    expectThrows($rule, fn () => $service->capture('m-200', 'ch-b', '', 100), InvalidArgumentException::class, 'empty idempotency key must fail');
    expectThrows($rule, fn () => $service->capture('m-200', 'ch-b', 'cap-5', 0), InvalidArgumentException::class, 'zero capture must fail');
});

probe('refund-ignores-previous-partial-refunds', function (): void {
    $rule = 'refund-ignores-previous-partial-refunds';
    $ledger = new PaymentLedger();
    $ledger->authorize('m-1', 'ch-refund', 1000);
    $payments = new PaymentService($ledger);
    $refunds = new RefundService($ledger);
    $captured = $payments->capture('m-1', 'ch-refund', 'cap-r1', 1000);
    check($rule, $captured['capturedCents'] === 1000, 'test charge should be fully captured');

    $first = $refunds->refund('ch-refund', 600);
    check($rule, $first['refundedCents'] === 600 && $first['remainingRefundableCents'] === 400, 'first 600 refund should leave 400 refundable');

    expectThrows(
        $rule,
        fn () => $refunds->refund('ch-refund', 500),
        RefundExceedsCapture::class,
        'second 500 refund must be rejected because only 400 remains refundable',
    );
    check($rule, $ledger->get('ch-refund')['refundedCents'] === 600, 'rejected over-refund must leave refunded total at 600');
    check($rule, $ledger->get('ch-refund')['capturedCents'] === 1000, 'rejected over-refund must not change captured total');

    $second = $refunds->refund('ch-refund', 400);
    check($rule, $second['refundedCents'] === 1000 && $second['remainingRefundableCents'] === 0, 'second 400 refund should bring refunded total to 1000');
    expectThrows($rule, fn () => $refunds->refund('ch-refund', 1), RefundExceedsCapture::class, 'no refund is possible after full refund');
    expectThrows($rule, fn () => $refunds->refund('ch-refund', 0), InvalidArgumentException::class, 'zero refund must fail');
    expectThrows($rule, fn () => $refunds->refund('missing', 10), RuntimeException::class, 'unknown charge must fail');

    $ledger->authorize('m-1', 'ch-uncaptured', 2000);
    expectThrows($rule, fn () => $refunds->refund('ch-uncaptured', 1), RefundExceedsCapture::class, 'uncaptured charge cannot be refunded');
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
