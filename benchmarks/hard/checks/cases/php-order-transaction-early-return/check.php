<?php
declare(strict_types=1);

require __DIR__ . '/src/InventoryRepository.php';
require __DIR__ . '/src/OrderService.php';

function check(bool $condition, string $message): void
{
    if (!$condition) {
        fwrite(STDOUT, "CHECK_FAIL: $message\n");
        exit(1);
    }
}

$pdo = new PDO('sqlite::memory:');
$pdo->setAttribute(PDO::ATTR_ERRMODE, PDO::ERRMODE_EXCEPTION);
$pdo->exec('CREATE TABLE inventory (sku TEXT PRIMARY KEY, available INTEGER NOT NULL)');
$pdo->exec('CREATE TABLE orders (id TEXT PRIMARY KEY, sku TEXT NOT NULL, quantity INTEGER NOT NULL)');
$pdo->exec("INSERT INTO inventory (sku, available) VALUES ('alpha', 1), ('beta', 5)");

$inventory = new InventoryRepository($pdo);
$service = new OrderService($pdo, $inventory);

$first = $service->placeOrder('order-1', 'alpha', 2);
check($first === false, 'insufficient inventory must reject the order');
check(!$pdo->inTransaction(), 'rejected order must not leave a transaction open');

try {
    $second = $service->placeOrder('order-2', 'beta', 1);
} catch (Throwable $error) {
    check(false, 'next order failed: ' . $error->getMessage());
}
check($second === true, 'next valid order must succeed');

try {
    $service->placeOrder('order-3', 'beta', -2);
    check(false, 'negative quantity must be rejected');
} catch (InvalidArgumentException $error) {
}
check(!$pdo->inTransaction(), 'rejected quantity must not leave a transaction open');

$orderIds = $pdo->query('SELECT id FROM orders ORDER BY id')->fetchAll(PDO::FETCH_COLUMN);
check($orderIds === ['order-2'], 'only the valid order should be stored: ' . json_encode($orderIds));

$alpha = (int) $pdo->query("SELECT available FROM inventory WHERE sku = 'alpha'")->fetchColumn();
$beta = (int) $pdo->query("SELECT available FROM inventory WHERE sku = 'beta'")->fetchColumn();
check($alpha === 1, "failed order must not change alpha stock, got $alpha");
check($beta === 4, "valid order should leave four beta units, got $beta");

fwrite(STDOUT, "CHECK_OK\n");
