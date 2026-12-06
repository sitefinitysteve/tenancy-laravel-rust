import { Head, Link } from '@inertiajs/react';
import Heading from '@/components/heading';
import { Button } from '@/components/ui/button';

export default function NoTenants() {
    return (
        <>
            <Head title="No tenants" />
            <div className="p-4">
                <Heading
                    title="You don't belong to any workspaces yet"
                    description="Create one, or ask a workspace's owner to add you. Each workspace is a tenant with a database of its own."
                />
                <Button asChild>
                    <Link href="/workspaces/create">New workspace</Link>
                </Button>
            </div>
        </>
    );
}

NoTenants.layout = {
    breadcrumbs: [{ title: 'Dashboard', href: '/dashboard' }],
};
