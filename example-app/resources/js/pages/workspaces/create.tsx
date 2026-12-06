import { Form, Head } from '@inertiajs/react';
import Heading from '@/components/heading';
import InputError from '@/components/input-error';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Spinner } from '@/components/ui/spinner';

export default function CreateWorkspace() {
    return (
        <>
            <Head title="New workspace" />
            <div className="p-4">
                <Heading
                    title="New workspace"
                    description="A workspace is a tenant: it gets a database of its own, and you become its owner."
                />

                <Form
                    action="/workspaces"
                    method="post"
                    disableWhileProcessing
                    className="flex max-w-md flex-col gap-6"
                >
                    {({ processing, errors }) => (
                        <>
                            <div className="grid gap-2">
                                <Label htmlFor="name">Name</Label>
                                <Input id="name" name="name" required autoFocus placeholder="Hooli" />
                                <InputError message={errors.name} />
                            </div>

                            <div className="grid gap-2">
                                <Label htmlFor="address">Address</Label>
                                <div className="flex items-center gap-1">
                                    <span className="text-sm text-muted-foreground">/</span>
                                    <Input
                                        id="address"
                                        name="address"
                                        required
                                        placeholder="hooli"
                                        className="font-mono"
                                    />
                                </div>
                                <p className="text-xs text-muted-foreground">
                                    Lowercase letters, numbers, dashes and underscores. Names the app keeps for itself,
                                    such as <span className="font-mono">admin</span> or{' '}
                                    <span className="font-mono">settings</span>, are refused.
                                </p>
                                <InputError message={errors.address} />
                            </div>

                            <Button type="submit" className="self-start" data-test="create-workspace-button">
                                {processing && <Spinner />}
                                Create workspace
                            </Button>
                        </>
                    )}
                </Form>
            </div>
        </>
    );
}

CreateWorkspace.layout = {
    breadcrumbs: [{ title: 'New workspace', href: '/workspaces/create' }],
};
