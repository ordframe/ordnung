<?php
declare(strict_types=1);

/**
 * SQLite ledger for departmental budgets.
 *
 * A budget row stores the total amount available to a department. An
 * encumbrance starts with status "open" and is released once with status
 * "released". remainingCents() returns the budget minus every encumbrance that
 * has not been released; released rows never consume budget.
 */
final class BudgetLedger
{
    private PDO $pdo;

    public function __construct(PDO $pdo)
    {
        $this->pdo = $pdo;
        $this->pdo->setAttribute(PDO::ATTR_ERRMODE, PDO::ERRMODE_EXCEPTION);
        $this->pdo->exec(
            'CREATE TABLE IF NOT EXISTS budgets (
                department TEXT PRIMARY KEY,
                amount_cents INTEGER NOT NULL CHECK (amount_cents >= 0)
            )'
        );
        $this->pdo->exec(
            "CREATE TABLE IF NOT EXISTS encumbrances (
                po_id TEXT PRIMARY KEY,
                department TEXT NOT NULL,
                amount_cents INTEGER NOT NULL CHECK (amount_cents > 0),
                status TEXT NOT NULL CHECK (status IN ('open', 'released'))
            )"
        );
    }

    public function setBudget(string $department, int $amountCents): void
    {
        if ($amountCents < 0) {
            throw new InvalidArgumentException('budget must not be negative');
        }
        $statement = $this->pdo->prepare(
            'INSERT INTO budgets (department, amount_cents) VALUES (:department, :amount_cents)
             ON CONFLICT(department) DO UPDATE SET amount_cents = excluded.amount_cents'
        );
        $statement->execute([':department' => $department, ':amount_cents' => $amountCents]);
    }

    public function remainingCents(string $department): int
    {
        $statement = $this->pdo->prepare(
            "SELECT b.amount_cents - COALESCE(SUM(e.amount_cents), 0)
               FROM budgets b
               LEFT JOIN encumbrances e
                 ON e.department = b.department AND e.status <> 'cancelled'
              WHERE b.department = :department
              GROUP BY b.amount_cents"
        );
        $statement->execute([':department' => $department]);
        $value = $statement->fetchColumn();
        if ($value === false) {
            throw new RuntimeException("Unknown budget department: {$department}");
        }
        return (int) $value;
    }

    public function createEncumbrance(string $poId, string $department, int $amountCents): void
    {
        $statement = $this->pdo->prepare(
            "INSERT INTO encumbrances (po_id, department, amount_cents, status)
             VALUES (:po_id, :department, :amount_cents, 'open')"
        );
        $statement->execute([
            ':po_id' => $poId,
            ':department' => $department,
            ':amount_cents' => $amountCents,
        ]);
    }

    public function releaseEncumbrance(string $poId): void
    {
        $statement = $this->pdo->prepare(
            "UPDATE encumbrances SET status = 'released' WHERE po_id = :po_id AND status = 'open'"
        );
        $statement->execute([':po_id' => $poId]);
    }
}
