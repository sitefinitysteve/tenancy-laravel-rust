import { Head } from '@inertiajs/react';
import Heading from '@/components/heading';

export default function NoTenants() {
    return (
        <>
            <Head title="No tenants" />
            <div className="p-4">
                <Heading
                    title="You don't belong to any tenants yet"
                    description="Tenants are added in the central database. Run the seeder, or attach yourself to a tenant, and its dashboard appears here."
                />
            </div>
        </>
    );
}

NoTenants.layout = {
    breadcrumbs: [{ title: 'Dashboard', href: '/dashboard' }],
};
