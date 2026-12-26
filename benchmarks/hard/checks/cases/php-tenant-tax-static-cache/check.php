<?php
declare(strict_types=1);

require __DIR__ . '/src/TaxRateProvider.php';
require __DIR__ . '/src/TaxCalculator.php';

function check(bool $condition, string $message): void
{
    if (!$condition) {
        fwrite(STDOUT, "CHECK_FAIL: $message\n");
        exit(1);
    }
}

final class TenantRates implements TaxRateProvider
{
    public array $calls = [];

    public function rateFor(string $tenantId, string $region, string $period): int
    {
        $this->calls[] = [$tenantId, $region, $period];
        return match ([$tenantId, $region, $period]) {
            ['tenant-a', 'DE', '2026-Q1'] => 1900,
            ['tenant-b', 'DE', '2026-Q1'] => 700,
            ['tenant-b', 'DE', '2026-Q2'] => 800,
            ['tenant-b', 'FR', '2026-Q1'] => 2000,
            ['tenant-b', 'A|B', 'C'] => 500,
            ['tenant-b', 'A', 'B|C'] => 600,
            default => 0,
        };
    }
}

$provider = new TenantRates();
$tenantA = new TaxCalculator($provider, 'tenant-a');
$tenantB = new TaxCalculator($provider, 'tenant-b');

check($tenantA->taxCents(10000, 'DE', '2026-Q1') === 1900, 'tenant A rate should yield 1900 cents');
check($tenantB->taxCents(10000, 'DE', '2026-Q1') === 700, 'tenant B must use its own rate of 700 cents');
check(count($provider->calls) === 2, 'both tenant rates should be loaded once, got ' . count($provider->calls));

check($tenantA->taxCents(10000, 'DE', '2026-Q1') === 1900, 'tenant A cached value changed');
check($tenantB->taxCents(10000, 'DE', '2026-Q1') === 700, 'tenant B cached value changed');
check(count($provider->calls) === 2, 'repeated lookups should hit the cache, got ' . count($provider->calls));

check($tenantB->taxCents(10000, 'DE', '2026-Q2') === 800, 'new period must load a new rate');
check(count($provider->calls) === 3, 'new period should trigger one provider call, got ' . count($provider->calls));

check($tenantB->taxCents(10000, 'A|B', 'C') === 500, 'first compound key');
check($tenantB->taxCents(10000, 'A', 'B|C') === 600, 'compound keys must not collide');
fwrite(STDOUT, "CHECK_OK\n");
