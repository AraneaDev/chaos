<?php

// As Composer loads the package: through the link in vendor.
spl_autoload_register(static function (string $class): void {
    if ($class === 'Harbour\Money\Coins') {
        require __DIR__ . '/vendor/harbour/money/src/Coins.php';
    }
});
