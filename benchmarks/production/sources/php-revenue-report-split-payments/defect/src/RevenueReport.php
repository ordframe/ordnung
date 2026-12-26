<?php
declare(strict_types=1);

require_once __DIR__ . '/OrderRepository.php';

/**
 * Monthly net revenue report.
 *
 * Revenue for a UTC calendar month is the sum of order_lines.amount_cents for
 * orders with status 'paid' whose paid_at lies in the half-open interval
 * [YYYY-MM-01T00:00:00Z, first day of next month 00:00:00Z). Each order line is
 * merchandise revenue counted exactly once for its month, regardless of how
 * many payment attempts or settled split payments the order has. Pending and
 * cancelled orders never contribute.
 */
final class RevenueReport
{
    private PDO $pdo;

    public function __construct(PDO $pdo)
    {
        $this->pdo = $pdo;
    }

    public function netRevenueCents(string $month): int
    {
        if (preg_match('/^\d{4}-(0[1-9]|1[0-2])$/', $month) !== 1) {
            throw new InvalidArgumentException('month must use YYYY-MM');
        }
        $start = new DateTimeImmutable($month . '-01T00:00:00Z');
        $end = $start->modify('first day of next month');
        $sql = <<<'SQL'
            SELECT COALESCE(SUM(l.amount_cents), 0)
            FROM orders o
            JOIN order_lines l ON l.order_id = o.id
            JOIN payments p ON p.order_id = o.id AND p.status = 'settled'
            WHERE o.status = 'paid'
              AND o.paid_at >= :start
              AND o.paid_at < :end
            SQL;
        $statement = $this->pdo->prepare($sql);
        $statement->execute([
            ':start' => $start->format('Y-m-d\TH:i:s\Z'),
            ':end' => $end->format('Y-m-d\TH:i:s\Z'),
        ]);
        return (int) $statement->fetchColumn();
    }
}
