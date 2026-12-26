<?php
declare(strict_types=1);

/**
 * Shared in-memory ledger for authorized card charges.
 *
 * Each charge belongs to one merchant and stores authorizedCents,
 * capturedCents and refundedCents. All amounts are positive whole cents.
 * Services enforce the invariants capturedCents <= authorizedCents and
 * refundedCents <= capturedCents.
 */
final class PaymentLedger
{
    /** @var array<string, array{merchantId:string, authorizedCents:int, capturedCents:int, refundedCents:int}> */
    private array $charges = [];

    public function authorize(string $merchantId, string $chargeId, int $amountCents): void
    {
        if ($amountCents <= 0) {
            throw new InvalidArgumentException('authorized amount must be positive');
        }
        if (isset($this->charges[$chargeId])) {
            throw new RuntimeException('charge already exists');
        }
        $this->charges[$chargeId] = [
            'merchantId' => $merchantId,
            'authorizedCents' => $amountCents,
            'capturedCents' => 0,
            'refundedCents' => 0,
        ];
    }

    /** @return array{merchantId:string, authorizedCents:int, capturedCents:int, refundedCents:int} */
    public function get(string $chargeId): array
    {
        if (!isset($this->charges[$chargeId])) {
            throw new RuntimeException("unknown charge: {$chargeId}");
        }
        return $this->charges[$chargeId];
    }

    /** @return array{merchantId:string, authorizedCents:int, capturedCents:int, refundedCents:int} */
    public function recordCapture(string $chargeId, int $amountCents): array
    {
        if (!isset($this->charges[$chargeId])) {
            throw new RuntimeException("unknown charge: {$chargeId}");
        }
        $this->charges[$chargeId]['capturedCents'] += $amountCents;
        return $this->charges[$chargeId];
    }

    /** @return array{merchantId:string, authorizedCents:int, capturedCents:int, refundedCents:int} */
    public function recordRefund(string $chargeId, int $amountCents): array
    {
        if (!isset($this->charges[$chargeId])) {
            throw new RuntimeException("unknown charge: {$chargeId}");
        }
        $this->charges[$chargeId]['refundedCents'] += $amountCents;
        return $this->charges[$chargeId];
    }
}
