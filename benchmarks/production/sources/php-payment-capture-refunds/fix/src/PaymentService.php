<?php
declare(strict_types=1);

require_once __DIR__ . '/PaymentLedger.php';

/**
 * Card capture API.
 *
 * capture() is idempotent per (merchantId, idempotencyKey): repeating the same
 * pair returns the first successful result without capturing again. The same
 * idempotencyKey sent by a different merchant is unrelated and must be
 * processed independently. The total of all captures on a charge may not
 * exceed its authorized amount, and a charge may only be captured by its own
 * merchant.
 */
final class PaymentService
{
    private PaymentLedger $ledger;

    /** @var array<string, array{chargeId:string, amountCents:int, capturedCents:int}> */
    private array $captureResults = [];

    public function __construct(PaymentLedger $ledger)
    {
        $this->ledger = $ledger;
    }

    /**
     * @return array{chargeId:string, amountCents:int, capturedCents:int}
     */
    public function capture(
        string $merchantId,
        string $chargeId,
        string $idempotencyKey,
        int $amountCents
    ): array {
        if ($idempotencyKey === '') {
            throw new InvalidArgumentException('idempotencyKey must not be empty');
        }
        if ($amountCents <= 0) {
            throw new InvalidArgumentException('amount must be positive');
        }
        $key = json_encode([$merchantId, $idempotencyKey], JSON_THROW_ON_ERROR);
        if (isset($this->captureResults[$key])) {
            return $this->captureResults[$key];
        }
        $charge = $this->ledger->get($chargeId);
        if ($charge['merchantId'] !== $merchantId) {
            throw new RuntimeException('charge does not belong to merchant');
        }
        if ($charge['capturedCents'] + $amountCents > $charge['authorizedCents']) {
            throw new RuntimeException('capture exceeds authorization');
        }
        $updated = $this->ledger->recordCapture($chargeId, $amountCents);
        $result = [
            'chargeId' => $chargeId,
            'amountCents' => $amountCents,
            'capturedCents' => $updated['capturedCents'],
        ];
        $this->captureResults[$key] = $result;
        return $result;
    }
}
