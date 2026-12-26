<?php
declare(strict_types=1);

require_once __DIR__ . '/PaymentLedger.php';

final class RefundExceedsCapture extends RuntimeException
{
}

/**
 * Refund API for captured card charges.
 *
 * A charge can receive any number of partial refunds, but the sum of all
 * refunds must not exceed capturedCents. A refund larger than the still
 * refundable amount (capturedCents minus refundedCents) throws
 * RefundExceedsCapture and leaves the ledger unchanged.
 */
final class RefundService
{
    private PaymentLedger $ledger;

    public function __construct(PaymentLedger $ledger)
    {
        $this->ledger = $ledger;
    }

    /**
     * @return array{chargeId:string, amountCents:int, refundedCents:int, remainingRefundableCents:int}
     */
    public function refund(string $chargeId, int $amountCents): array
    {
        if ($amountCents <= 0) {
            throw new InvalidArgumentException('refund amount must be positive');
        }
        $charge = $this->ledger->get($chargeId);
        $refundable = $charge['capturedCents'] - $charge['refundedCents'];
        if ($amountCents > $refundable) {
            throw new RefundExceedsCapture('refund exceeds captured amount');
        }
        $updated = $this->ledger->recordRefund($chargeId, $amountCents);
        return [
            'chargeId' => $chargeId,
            'amountCents' => $amountCents,
            'refundedCents' => $updated['refundedCents'],
            'remainingRefundableCents' => $updated['capturedCents'] - $updated['refundedCents'],
        ];
    }
}
