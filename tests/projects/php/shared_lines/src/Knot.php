<?php

declare(strict_types=1);

namespace App;

final class Knot { public static function tie(int $a, int $b): int { if ($a > $b) { return $a - $b; } return $a * $b; } }
