<?php
declare(strict_types=1);

/**
 * SQLite schema and fixture helpers for the finance revenue report.
 *
 * orders(id, status, paid_at): status is 'pending', 'paid' or 'cancelled';
 *   paid_at is a UTC ISO-8601 timestamp such as 2026-04-30T23:59:59Z and is
 *   null until the order is paid.
 * order_lines(order_id, amount_cents): net merchandise amount per line (tax
 *   and shipping excluded); an order may have several lines.
 * payments(id, order_id, status, amount_cents): append-only payment attempts.
 *   An order can have any number of settled payments (deposit plus balance or
 *   split tenders), as well as failed attempts. The payments table only
 *   records how an order was collected and does not change its line amounts.
 *
 * All money values are integer cents.
 */
final class OrderRepository
{
    private PDO $pdo;

    public function __construct(PDO $pdo)
    {
        $this->pdo = $pdo;
        $this->pdo->setAttribute(PDO::ATTR_ERRMODE, PDO::ERRMODE_EXCEPTION);
        $this->pdo->exec(
            'CREATE TABLE orders (
                id TEXT PRIMARY KEY,
                status TEXT NOT NULL CHECK (status IN (\'pending\', \'paid\', \'cancelled\')),
                paid_at TEXT NULL
            )'
        );
        $this->pdo->exec(
            'CREATE TABLE order_lines (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                order_id TEXT NOT NULL REFERENCES orders(id),
                amount_cents INTEGER NOT NULL
            )'
        );
        $this->pdo->exec(
            'CREATE TABLE payments (
                id TEXT PRIMARY KEY,
                order_id TEXT NOT NULL REFERENCES orders(id),
                status TEXT NOT NULL CHECK (status IN (\'settled\', \'failed\', \'void\')),
                amount_cents INTEGER NOT NULL
            )'
        );
    }

    public function addOrder(string $id, string $status, ?string $paidAt): void
    {
        $statement = $this->pdo->prepare(
            'INSERT INTO orders (id, status, paid_at) VALUES (:id, :status, :paid_at)'
        );
        $statement->execute([':id' => $id, ':status' => $status, ':paid_at' => $paidAt]);
    }

    public function addLine(string $orderId, int $amountCents): void
    {
        $statement = $this->pdo->prepare(
            'INSERT INTO order_lines (order_id, amount_cents) VALUES (:order_id, :amount_cents)'
        );
        $statement->execute([':order_id' => $orderId, ':amount_cents' => $amountCents]);
    }

    public function addPayment(string $id, string $orderId, string $status, int $amountCents): void
    {
        $statement = $this->pdo->prepare(
            'INSERT INTO payments (id, order_id, status, amount_cents)
             VALUES (:id, :order_id, :status, :amount_cents)'
        );
        $statement->execute([
            ':id' => $id,
            ':order_id' => $orderId,
            ':status' => $status,
            ':amount_cents' => $amountCents,
        ]);
    }
}
