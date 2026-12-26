<?php

declare(strict_types=1);

namespace App;

final class Archive
{
    /** @var list<string> */
    public array $log = [];

    public function read(string $page): string
    {
        try {
            return $this->fetch($page);
        } catch (\InvalidArgumentException | \DomainException $error) {
            $this->log[] = $error->getMessage();

            return '';
        } finally {
            $this->log[] = 'closed';
        }
    }

    private function fetch(string $page): string
    {
        if ($page === '') {
            throw new \InvalidArgumentException('no page');
        }

        return "text of $page";
    }
}
