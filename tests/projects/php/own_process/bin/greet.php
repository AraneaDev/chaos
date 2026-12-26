<?php

declare(strict_types=1);

require __DIR__ . '/../bootstrap.php';

echo str_repeat('hello ', App\Greeter::times((int) $argv[1]));
exit(App\Greeter::code($argc > 2));
