def _s(body):
    return body.strip("\n") + "\n"


CASES = [
    {
        "id": "php-procurement-budget-encumbrance",
        "title": "Purchase order approval rejects the exact budget and cancellation fails to release encumbrance",
        "language": "php",
        "category": "transactions",
        "tags": ["budget", "encumbrance", "sqlite", "status-mismatch", "multi-defect"],
        "fix_summary": (
            "Allow an encumbrance equal to the remaining budget and make remainingCents ignore rows whose status is "
            "'released', matching the status written by releaseEncumbrance."
        ),
        "files": {
            "src/BudgetLedger.php": _s(r'''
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
                 ON e.department = b.department AND e.status <> 'released'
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
'''),
            "src/PurchaseOrderService.php": _s(r'''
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
            if ($amountCents > $remaining) {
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
'''),
        },
        "defects": [
            {
                "rule": "budget-boundary-rejects-exact-remaining",
                "summary": (
                    "PurchaseOrderService.approve rejects an amount equal to the remaining budget because it checks "
                    "amountCents >= remaining. A PO for exactly the 1000.00 EUR left in a department cannot be "
                    "approved, although the contract allows encumbrances up to and including remaining budget."
                ),
                "edits": [
                    (
                        "src/PurchaseOrderService.php",
                        "            if ($amountCents > $remaining) {",
                        "            if ($amountCents >= $remaining) {",
                    ),
                ],
                "anchors": [
                    ("src/PurchaseOrderService.php", "if ($amountCents >= $remaining) {"),
                ],
                "oracle": {
                    "severity": "error",
                    "rule": "budget-boundary-rejects-exact-remaining",
                    "message": (
                        "The budget check uses >=, so spending the exact remaining budget is rejected as over budget."
                    ),
                    "suggestion": "Reject only when amountCents > remaining so equality is allowed.",
                },
            },
            {
                "rule": "encumbrance-release-status-mismatch",
                "summary": (
                    "releaseEncumbrance writes status 'released', but remainingCents filters with "
                    "e.status <> 'cancelled'. A released row therefore still counts as consuming budget: after a "
                    "500.00 EUR PO is cancelled from a 1000.00 EUR budget, remainingCents still reports 500.00 EUR "
                    "instead of 1000.00 EUR and new purchases remain blocked."
                ),
                "edits": [
                    (
                        "src/BudgetLedger.php",
                        '''                 ON e.department = b.department AND e.status <> 'released'
''',
                        '''                 ON e.department = b.department AND e.status <> 'cancelled'
''',
                    ),
                ],
                "anchors": [
                    ("src/BudgetLedger.php", "AND e.status <> 'cancelled'"),
                ],
                "oracle": {
                    "severity": "error",
                    "rule": "encumbrance-release-status-mismatch",
                    "message": (
                        "The remaining-budget query excludes status 'cancelled', while releaseEncumbrance stores "
                        "'released'; released encumbrances continue to consume budget."
                    ),
                    "suggestion": (
                        "Exclude e.status = 'released' (or use the same shared status constant in both queries)."
                    ),
                },
            },
        ],
    },
    {
        "id": "php-payment-capture-refunds",
        "title": "Capture idempotency keys collide across merchants and refunds ignore earlier partial refunds",
        "language": "php",
        "category": "payments",
        "tags": ["payments", "idempotency", "multi-tenant", "cumulative-refund", "multi-defect"],
        "fix_summary": (
            "Namespace capture idempotency keys by merchant and validate each refund against captured minus already "
            "refunded cents."
        ),
        "files": {
            "src/PaymentLedger.php": _s(r'''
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
'''),
            "src/PaymentService.php": _s(r'''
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
'''),
            "src/RefundService.php": _s(r'''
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
'''),
        },
        "defects": [
            {
                "rule": "capture-idempotency-key-not-merchant-scoped",
                "summary": (
                    "PaymentService.capture stores idempotency results under the bare idempotencyKey instead of "
                    "merchantId plus key. After merchant m-100 captures charge ch-a with key cap-1, merchant "
                    "m-200 sending cap-1 for its own charge ch-b receives m-100's cached result; ch-b is never "
                    "captured."
                ),
                "edits": [
                    (
                        "src/PaymentService.php",
                        "        $key = json_encode([$merchantId, $idempotencyKey], JSON_THROW_ON_ERROR);",
                        "        $key = $idempotencyKey;",
                    ),
                ],
                "anchors": [
                    ("src/PaymentService.php", "$key = $idempotencyKey;"),
                ],
                "oracle": {
                    "severity": "error",
                    "rule": "capture-idempotency-key-not-merchant-scoped",
                    "message": (
                        "The idempotency cache key omits merchantId, so merchants sharing a common key string "
                        "receive each other's capture result and skip their own capture."
                    ),
                    "suggestion": "Scope stored capture results by both merchantId and idempotencyKey.",
                },
            },
            {
                "rule": "refund-ignores-previous-partial-refunds",
                "summary": (
                    "RefundService compares each requested refund only with the charge's capturedCents, ignoring "
                    "refundedCents already paid back. On a 10.00 EUR capture, a 6.00 EUR refund followed by a "
                    "5.00 EUR refund is accepted, bringing total refunds to 11.00 EUR above the captured amount."
                ),
                "edits": [
                    (
                        "src/RefundService.php",
                        '''        $refundable = $charge['capturedCents'] - $charge['refundedCents'];
        if ($amountCents > $refundable) {
''',
                        '''        $capturedCents = $charge['capturedCents'];
        if ($amountCents > $capturedCents) {
''',
                    ),
                ],
                "anchors": [
                    ("src/RefundService.php", "$capturedCents = $charge['capturedCents'];"),
                    ("src/RefundService.php", "if ($amountCents > $capturedCents) {"),
                ],
                "oracle": {
                    "severity": "error",
                    "rule": "refund-ignores-previous-partial-refunds",
                    "message": (
                        "Each refund is checked against the full captured amount rather than the remaining "
                        "refundable balance, so successive partial refunds can exceed the capture."
                    ),
                    "suggestion": "Compare the request with capturedCents - refundedCents, then re-read remaining after posting.",
                },
            },
        ],
    },
    {
        "id": "php-revenue-report-split-payments",
        "title": "Monthly revenue report joins payments and multiplies order lines for split payments",
        "language": "php",
        "category": "reporting",
        "tags": ["sql", "sqlite", "aggregation", "revenue", "reporting"],
        "fix_summary": "Aggregate order lines for paid orders in the month without joining the payments table.",
        "files": {
            "src/OrderRepository.php": _s(r'''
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
'''),
            "src/RevenueReport.php": _s(r'''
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
'''),
        },
        "defects": [
            {
                "rule": "split-payments-duplicate-revenue",
                "summary": (
                    "RevenueReport.netRevenueCents joins the payments table and keeps only settled payments per "
                    "order. An April order with two lines totalling 125.00 EUR and two settled split payments "
                    "(50.00 EUR and 75.00 EUR) is counted twice, inflating that order to 250.00 EUR; paid orders "
                    "without a settled payment row are dropped entirely."
                ),
                "edits": [
                    (
                        "src/RevenueReport.php",
                        '''            JOIN order_lines l ON l.order_id = o.id
            WHERE o.status = 'paid'
''',
                        '''            JOIN order_lines l ON l.order_id = o.id
            JOIN payments p ON p.order_id = o.id AND p.status = 'settled'
            WHERE o.status = 'paid'
''',
                    ),
                ],
                "anchors": [
                    ("src/RevenueReport.php", "JOIN payments p ON p.order_id = o.id AND p.status = 'settled'"),
                ],
                "oracle": {
                    "severity": "error",
                    "rule": "split-payments-duplicate-revenue",
                    "message": (
                        "Joining each order to all of its settled payments multiplies every order line by the "
                        "number of settled payments, so split-paid orders inflate monthly revenue."
                    ),
                    "suggestion": (
                        "Report from orders and order_lines only (or aggregate payments separately before joining); "
                        "do not multiply merchandise lines by payment rows."
                    ),
                },
            },
        ],
    },
]
