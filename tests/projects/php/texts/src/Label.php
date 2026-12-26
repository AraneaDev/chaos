<?php

declare(strict_types=1);

namespace App;

final class Label
{
    public static function of(string $name, string $note = ''): string
    {
        return 'Dear ' . $name . $note;
    }
}
