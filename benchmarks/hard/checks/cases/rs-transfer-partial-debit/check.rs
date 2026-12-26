mod limits;
mod wallet;

use limits::{TransferError, MAX_BALANCE_CENTS};
use wallet::WalletBook;

fn check(condition: bool, message: &str) {
    if !condition {
        println!("CHECK_FAIL: {}", message);
        std::process::exit(1);
    }
}

fn main() {
    let mut book = WalletBook::default();
    book.open(1, 9_500_000).unwrap();
    book.open(2, 8_000_000).unwrap();

    let result = book.transfer(1, 2, 2_500_000);
    check(
        result == Err(TransferError::BalanceLimitExceeded),
        "transfer above MAX_BALANCE_CENTS must fail",
    );
    check(
        book.balance(1) == Some(9_500_000),
        "failed transfer must leave the source balance unchanged",
    );
    check(
        book.balance(2) == Some(8_000_000),
        "failed transfer must leave the destination balance unchanged",
    );

    let ok = book.transfer(1, 2, 1_000_000);
    check(ok.is_ok(), "valid transfer must succeed");
    check(book.balance(1) == Some(8_500_000), "source was not debited correctly");
    check(book.balance(2) == Some(9_000_000), "destination was not credited correctly");

    let missing = book.transfer(1, 99, 100);
    check(missing == Err(TransferError::UnknownAccount), "unknown destination must fail");
    check(
        book.balance(1) == Some(8_500_000),
        "unknown destination must not debit the source",
    );
    check(book.balance(99).is_none(), "unknown destination must not be created");

    let too_much = book.transfer(2, 1, MAX_BALANCE_CENTS);
    check(too_much == Err(TransferError::InsufficientFunds), "insufficient funds must fail");
    check(
        book.balance(1) == Some(8_500_000) && book.balance(2) == Some(9_000_000),
        "insufficient-funds failure must leave both balances unchanged",
    );

    println!("CHECK_OK");
}
