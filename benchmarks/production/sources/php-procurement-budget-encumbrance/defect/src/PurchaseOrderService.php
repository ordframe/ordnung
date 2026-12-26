<?php
declare(strict_types=1);

require_once __DIR__ . '/BudgetLedger.php';

final class BudgetExceeded extends RuntimeException
{
}

/**
 * Approves and cancels purchase orders against a BudgetLedger.
 *
 * approve() may reserve any positive amount up to and including the
 * department's remaining budget. If the amount exceeds the remaining budget it
 * throws BudgetExceeded and changes neither purchase_orders nor encumbrances.
 * cancel() releases the PO's open encumbrance and marks the PO cancelled;
 * cancelling an already cancelled PO is a no-op.
 */
final class PurchaseOrderService
{
    private PDO $pdo;
    private BudgetLedger $ledger;

    public function __construct(PDO $pdo, BudgetLedger $ledger)
    {
        $this->pdo = $pdo;
        $this->ledger = $ledger;
        $this->pdo->exec(
            "CREATE TABLE IF NOT EXISTS purchase_orders (
                po_id TEXT PRIMARY KEY,
                department TEXT NOT NULL,
                amount_cents INTEGER NOT NULL CHECK (amount_cents > 0),
                status TEXT NOT NULL CHECK (status IN ('approved', 'cancelled'))
            )"
        );
    }

    public function approve(string $poId, string $department, int $amountCents): void
    {
        if ($amountCents <= 0) {
            throw new InvalidArgumentException('amount must be positive');
        }
        $this->pdo->beginTransaction();
        try {
            $remaining = $this->ledger->remainingCents($department);
            if ($amountCents >= $remaining) {
                throw new BudgetExceeded("insufficient budget for {$poId}");
            }
            $this->ledger->createEncumbrance($poId, $department, $amountCents);
            $insert = $this->pdo->prepare(
                "INSERT INTO purchase_orders (po_id, department, amount_cents, status)
                 VALUES (:po_id, :department, :amount_cents, 'approved')"
            );
            $insert->execute([
                ':po_id' => $poId,
                ':department' => $department,
                ':amount_cents' => $amountCents,
            ]);
            $this->pdo->commit();
        } catch (Throwable $error) {
            if ($this->pdo->inTransaction()) {
                $this->pdo->rollBack();
            }
            throw $error;
        }
    }

    public function cancel(string $poId): void
    {
        $this->pdo->beginTransaction();
        try {
            $update = $this->pdo->prepare(
                "UPDATE purchase_orders SET status = 'cancelled' WHERE po_id = :po_id AND status = 'approved'"
            );
            $update->execute([':po_id' => $poId]);
            $this->ledger->releaseEncumbrance($poId);
            $this->pdo->commit();
        } catch (Throwable $error) {
            if ($this->pdo->inTransaction()) {
                $this->pdo->rollBack();
            }
            throw $error;
        }
    }

    public function status(string $poId): ?string
    {
        $statement = $this->pdo->prepare('SELECT status FROM purchase_orders WHERE po_id = :po_id');
        $statement->execute([':po_id' => $poId]);
        $value = $statement->fetchColumn();
        return $value === false ? null : (string) $value;
    }
}
